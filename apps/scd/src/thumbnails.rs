use anyhow::{Result, ensure};
use sc_client::Client;
use sc_ipc::{ImageSource, IpcResponse, Task, WorkerJob};
use sc_model::{ItemId, Mime};
use scd::worker::Worker;
use std::{
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};
use tokio::{sync::Mutex, task::spawn_blocking};

/// One worker and one publisher. A cache hit needs neither the source Blob
/// nor a running worker. The filename is keyed by immutable content identity.
pub struct Thumbnails {
    root: PathBuf,
    worker: Mutex<Worker>,
}

impl Thumbnails {
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.join("thumbnails"),
            worker: Mutex::new(Worker::lazy()),
        }
    }

    pub async fn shutdown(&self) -> Result<()> {
        self.worker.lock().await.shutdown().await
    }

    async fn cached(&self, path: &Path) -> Result<bool> {
        let root = self.root.clone();
        let path = path.to_owned();
        spawn_blocking(move || {
            sc_storage::private_dir(&root)?;
            if !path.is_file() {
                return Ok(false);
            }
            // A reader (e.g. WIC) may deny write sharing. The PNG is still usable.
            let _ = fs::File::options()
                .write(true)
                .open(path)
                .and_then(|file| file.set_modified(SystemTime::now()));
            Ok(true)
        })
        .await?
    }

    pub async fn load(&self, client: &Client, item_id: ItemId) -> Result<IpcResponse> {
        ensure!(!client.encrypted(), "vault thumbnails disabled");
        let path = self.root.join(format!("{}.png", hex::encode(item_id.0)));
        if self.cached(&path).await? {
            return Ok(IpcResponse::Thumbnail {
                item_id,
                path,
                cached: true,
            });
        }
        let worker = self.worker.lock().await;
        // Another request may have published this thumbnail while we waited.
        if self.cached(&path).await? {
            return Ok(IpcResponse::Thumbnail {
                item_id,
                path,
                cached: true,
            });
        }
        let (mime, input) = client.image_source(item_id).await?;
        let source = match mime {
            Mime::Png => ImageSource::Png,
            Mime::Jpeg => ImageSource::Jpeg,
            _ => anyhow::bail!("unsupported thumbnail"),
        };
        let root = self.root.clone();
        let tmp = spawn_blocking(move || tempfile::tempdir_in(root)).await??;
        let output = tmp.path().join("thumbnail.png");
        let result = worker
            .run(WorkerJob {
                input,
                output: output.clone(),
                task: Task::GenerateThumbnail(source),
            })
            .await;
        let root = self.root.clone();
        spawn_blocking(move || {
            let _tempdir = tmp;
            result?;
            ensure!(output.metadata()?.len() > 0, "empty thumbnail");
            fs::rename(output, &path)?;
            evict(&root, &path, 256, 64 * 1024 * 1024)?;
            Ok(IpcResponse::Thumbnail {
                item_id,
                path,
                cached: false,
            })
        })
        .await?
    }
}

fn evict(root: &Path, keep: &Path, count: usize, limit: u64) -> Result<()> {
    let mut entries = Vec::new();
    let mut bytes = 0;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().is_none_or(|s| s != "png") {
            continue;
        }
        let meta = entry.metadata()?;
        bytes += meta.len();
        if path != keep {
            entries.push((meta.modified()?, path, meta.len()));
        }
    }
    entries.sort_unstable();
    let mut remaining = entries.len() + 1;
    for (_, path, len) in entries {
        if remaining <= count && bytes <= limit {
            break;
        }
        // A WIC decoder may still hold this file without delete sharing.
        // Keep it in the budget and continue with the next oldest candidate.
        if fs::remove_file(path).is_err() {
            continue;
        }
        remaining -= 1;
        bytes -= len;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn read_only_hit_does_not_wait_for_busy_worker() -> Result<()> {
        use std::time::Duration;
        let dir = tempfile::tempdir()?;
        let server =
            sc_server::run_server(dir.path().join("server"), "127.0.0.1:0".parse()?).await?;
        let uri = server.pairing_uri(&server.address.to_string()).await?;
        let root = dir.path().join("client");
        let client = Client::start(
            &root,
            sc_client::pair(&uri, "test").await?,
            Default::default(),
        )?;
        let cache = Thumbnails::new(&root);
        let item_id = ItemId([1; 32]);
        sc_storage::private_dir(&cache.root)?;
        let path = cache.root.join(format!("{}.png", hex::encode(item_id.0)));
        fs::write(&path, b"cached")?;
        let mut mode = path.metadata()?.permissions();
        mode.set_readonly(true);
        fs::set_permissions(&path, mode)?;
        let _busy = cache.worker.lock().await;
        let hit =
            tokio::time::timeout(Duration::from_secs(2), cache.load(&client, item_id)).await??;
        assert_eq!(
            hit,
            IpcResponse::Thumbnail {
                item_id,
                path,
                cached: true
            }
        );
        Ok(())
    }

    #[test]
    fn eviction_skips_an_undeletable_entry() -> Result<()> {
        let dir = tempfile::tempdir()?;
        // remove_file cannot remove a directory on either Windows or Unix.
        let locked = dir.path().join("locked.png");
        fs::create_dir(&locked)?;
        let next = dir.path().join("next.png");
        fs::File::create(&next)?;
        let keep = dir.path().join("keep.png");
        fs::File::create(&keep)?;
        evict(dir.path(), &keep, 1, u64::MAX)?;
        assert!(locked.exists() && keep.exists() && !next.exists());
        Ok(())
    }

    #[test]
    fn evict_least_recent_and_respect_bytes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        for (n, age) in [(1, 2), (2, 1), (3, 3)] {
            let file = fs::File::create(dir.path().join(format!("{n}.png")))?;
            file.set_len(10)?;
            file.set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(age))?;
        }
        let newest = dir.path().join("3.png");
        evict(dir.path(), &newest, 2, 40)?;
        assert!(!dir.path().join("2.png").exists());
        assert!(dir.path().join("1.png").exists());
        evict(dir.path(), &newest, 2, 10)?;
        assert!(!dir.path().join("1.png").exists() && newest.exists());
        Ok(())
    }
}
