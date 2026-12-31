use super::*;
use futures_util::{StreamExt, stream};
use sc_core::tree::Graph;
use sc_protocol::{HAVE_LIMIT, HAVE_PAGE, HaveBlobs, PLAN_LIMIT, TreePlan, TreeRequest};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Default)]
pub struct TreeTransfer {
    pub probe_rounds: usize,
    pub leaves: usize,
    pub leaf_bytes: u64,
    pub chunk_manifests: usize,
    pub trees: usize,
}

impl Transport {
    async fn post_cbor(&self, path: &str, bytes: Vec<u8>, limit: usize) -> Result<Bytes> {
        let res = self.request(Method::POST, path, body(bytes)).await?;
        ensure!(
            res.status() == StatusCode::OK,
            "{path}: HTTP {}",
            res.status()
        );
        Ok(timeout(
            Duration::from_secs(30),
            Limited::new(res.into_body(), limit).collect(),
        )
        .await?
        .map_err(io::Error::other)?
        .to_bytes())
    }

    async fn probe(&self, ids: HaveBlobs) -> Result<HaveBlobs> {
        let mut pages = vec![HaveBlobs::default()];
        for (role, group) in [ids.blobs, ids.chunks, ids.trees].into_iter().enumerate() {
            for id in group {
                if pages.last().is_some_and(|p| p.len() == HAVE_PAGE) {
                    pages.push(HaveBlobs::default());
                }
                let page = pages.last_mut().expect("first page");
                match role {
                    0 => page.blobs.push(id),
                    1 => page.chunks.push(id),
                    _ => page.trees.push(id),
                }
            }
        }
        let mut missing = HaveBlobs::default();
        let mut replies = stream::iter(pages)
            .map(|page| async move {
                let bytes = self
                    .post_cbor("blobs/have", page.encode()?, HAVE_LIMIT)
                    .await?;
                let result = HaveBlobs::decode(&bytes)?;
                for (requested, returned) in [
                    (page.blobs, &result.blobs),
                    (page.chunks, &result.chunks),
                    (page.trees, &result.trees),
                ] {
                    let mut allowed: HashSet<_> = requested.into_iter().collect();
                    ensure!(
                        returned.iter().all(|id| allowed.remove(id)),
                        "invalid HaveBlobs response"
                    );
                }
                Ok::<_, anyhow::Error>(result)
            })
            .buffer_unordered(32);
        while let Some(page) = replies.try_next().await? {
            missing.blobs.extend(page.blobs);
            missing.chunks.extend(page.chunks);
            missing.trees.extend(page.trees);
        }
        Ok(missing)
    }

    pub(super) async fn seal_manifest(&self, cas: &Cas, id: BlobId, chunks: bool) -> Result<()> {
        let suffix = if chunks { "/chunks" } else { "" };
        let path = format!("trees/{}{suffix}", hex::encode(id.0));
        let data = tokio::fs::read(cas.path(id)).await?;
        let res = self.request(Method::PUT, &path, body(data)).await?;
        ensure!(
            res.status() == StatusCode::NO_CONTENT,
            "seal: HTTP {}",
            res.status()
        );
        Ok(())
    }

    pub async fn put_tree(&self, cas: &Cas, root: BlobId) -> Result<TreeTransfer> {
        let source = cas.clone();
        let graph = tokio::task::spawn_blocking(move || Graph::load(&source, root)).await??;
        let mut ids = HaveBlobs {
            blobs: graph.leaves.keys().copied().collect(),
            chunks: graph.chunks.keys().copied().collect(),
            trees: graph.order.clone(),
        };
        let mut rounds = 1;
        let missing = if ids.len() <= HAVE_PAGE {
            self.probe(ids).await?
        } else {
            let dirs = self
                .probe(HaveBlobs {
                    trees: std::mem::take(&mut ids.trees),
                    ..Default::default()
                })
                .await?;
            let missing: HashSet<_> = dirs.trees.into_iter().collect();
            let known = graph
                .order
                .iter()
                .filter(|id| !missing.contains(id))
                .copied()
                .collect();
            let needed = graph.needed(root, &known);
            ids.blobs.retain(|id| needed.contains(id));
            ids.chunks.retain(|id| needed.contains(id));
            let mut result = if ids.is_empty() {
                ids
            } else {
                rounds += 1;
                self.probe(ids).await?
            };
            result.trees = graph
                .order
                .iter()
                .filter(|id| missing.contains(id))
                .copied()
                .collect();
            result
        };
        let stats = TreeTransfer {
            probe_rounds: rounds,
            leaves: missing.blobs.len(),
            leaf_bytes: missing.blobs.iter().map(|id| graph.leaves[id]).sum(),
            chunk_manifests: missing.chunks.len(),
            trees: missing.trees.len(),
        };
        stream::iter(missing.blobs)
            .map(Ok)
            .try_for_each_concurrent(4, |id| self.put(cas, id))
            .await?;
        for id in missing.chunks {
            self.seal_manifest(cas, id, true).await?;
        }
        let dirs: HashSet<_> = missing.trees.into_iter().collect();
        for id in graph.order {
            if dirs.contains(&id) {
                self.seal_manifest(cas, id, false).await?;
            }
        }
        Ok(stats)
    }

    pub async fn tree_plan(&self, root: BlobId, known: &TreeRequest) -> Result<TreePlan> {
        let path = format!("trees/{}/plan", hex::encode(root.0));
        Ok(TreePlan::decode(
            &self.post_cbor(&path, known.encode()?, PLAN_LIMIT).await?,
        )?)
    }

    pub async fn get_tree(&self, cas: &Cas, root: BlobId) -> Result<Graph> {
        self.get_tree_limited(cas, root, None).await
    }

    pub(crate) async fn get_tree_limited(
        &self,
        cas: &Cas,
        root: BlobId,
        limits: Option<sc_core::tree::preflight::Limits>,
    ) -> Result<Graph> {
        let previous = *self.recent_tree.lock().expect("last directory");
        let cache = cas.clone();
        let known = tokio::task::spawn_blocking(move || {
            let mut known = TreeRequest::default();
            if let Some(id) = previous
                && let Ok(graph) = Graph::load(&cache, id)
                && graph
                    .leaves
                    .iter()
                    .all(|(&id, &len)| cache.path(id).metadata().is_ok_and(|m| m.len() == len))
            {
                known.known_subtrees = graph.order;
                known
                    .known_blobs
                    .extend(graph.leaves.keys().chain(graph.chunks.keys()));
            }
            known
        })
        .await?;
        let plan = self.tree_plan(root, &known).await?;
        let cache = cas.clone();
        let (graph, missing) = tokio::task::spawn_blocking(move || -> Result<_> {
            let mut manifests: HashMap<_, _> = plan
                .trees
                .into_iter()
                .chain(plan.chunks)
                .map(|b| (BlobId::digest(&b), b))
                .collect();
            let graph = Graph::read(root, |id| {
                if let Some(bytes) = manifests.remove(&id) {
                    cache.put(id, bytes.as_slice())?;
                    Ok(bytes)
                } else {
                    Graph::manifest(&cache, id)
                }
            })?;
            ensure!(manifests.is_empty(), "unrelated manifests in plan");
            if let Some(limits) = limits {
                graph.check_limits(root, limits)?;
            }
            let mut leaves: HashSet<_> = plan.leaves.into_iter().collect();
            let mut missing = Vec::new();
            for (&id, &size) in &graph.leaves {
                let supplied = leaves.remove(&id);
                if !cache.path(id).metadata().is_ok_and(|m| m.len() == size) {
                    ensure!(supplied, "incomplete tree plan");
                    missing.push((id, size));
                }
            }
            ensure!(leaves.is_empty(), "unrelated leaves in plan");
            Ok((graph, missing))
        })
        .await??;
        stream::iter(missing)
            .map(Ok)
            .try_for_each_concurrent(4, |(id, size)| self.get(cas.clone(), id, size))
            .await?;
        *self.recent_tree.lock().expect("last directory") = Some(root);
        Ok(graph)
    }
}
