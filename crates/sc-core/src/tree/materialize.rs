use super::*;
use unicode_normalization::UnicodeNormalization;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Unix,
    Windows,
    Android,
    Mac,
}
impl Target {
    pub fn native() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else if cfg!(target_os = "android") {
            Self::Android
        } else if cfg!(target_os = "macos") {
            Self::Mac
        } else {
            Self::Unix
        }
    }
    fn clean(self, name: &str) -> String {
        if !matches!(self, Self::Android | Self::Windows) {
            return name.into();
        }
        let mut clean: String = name
            .chars()
            .map(|c| {
                if c.is_control() || r#"<>:"/\|?*"#.contains(c) {
                    '_'
                } else {
                    c
                }
            })
            .collect();
        clean.truncate(clean.trim_end_matches([' ', '.']).len());
        if clean.is_empty() {
            return "_".into();
        }
        if crate::files::check_name(&clean).is_err() {
            clean.insert(0, '_');
        }
        truncate(&clean, 255)
            .trim_end_matches([' ', '.'])
            .to_owned()
    }
    fn key(self, name: &str) -> String {
        if self == Self::Unix {
            return name.into();
        }
        name.nfc().flat_map(char::to_uppercase).nfc().collect()
    }

    // Reserve original names first, including names that already look like a suffix.
    fn names(self, tree: &TreeManifest) -> Vec<String> {
        let mut used = HashSet::new();
        let mut collisions = Vec::new();
        let mut names = Vec::new();
        for entry in &tree.entries {
            let name = self.clean(&entry.path()[0]);
            if !used.insert(self.key(&name)) {
                collisions.push(names.len());
            }
            names.push(name);
        }
        for index in collisions {
            let raw = &tree.entries[index].path()[0];
            let name = &names[index];
            let (stem, ext) = name
                .rfind('.')
                .filter(|&i| i > 0)
                .map_or((name.as_str(), ""), |i| name.split_at(i));
            let ext = truncate(ext, 240).trim_end_matches([' ', '.']);
            let stem = truncate(stem, 246 - ext.len());
            let digest = BlobId::digest(raw.as_bytes());
            let hash = u16::from_be_bytes([digest.0[0], digest.0[1]]);
            for attempt in 0u32.. {
                let n = hash.wrapping_add(attempt as u16);
                let prefix = if attempt <= u16::MAX as u32 {
                    String::new()
                } else {
                    format!("{}_", attempt >> 16)
                };
                let candidate = format!(
                    "{}{prefix}__sc_{n:04x}{ext}",
                    truncate(stem, 246 - ext.len() - prefix.len())
                );
                if used.insert(self.key(&candidate)) {
                    names[index] = candidate;
                    break;
                }
            }
        }
        names
    }
}

fn truncate(s: &str, limit: usize) -> &str {
    &s[..s.floor_char_boundary(limit)]
}

pub struct TreeMaterializer<'a> {
    pub cas: &'a Cas,
    pub target: Target,
}

impl TreeMaterializer<'_> {
    pub fn materialize(&self, root: BlobId, dest: &Path) -> Result<()> {
        let graph = Graph::load(self.cas, root)?;
        for (&id, &size) in &graph.leaves {
            ensure!(
                self.cas.open(id)?.metadata()?.len() == size,
                "leaf size mismatch"
            );
        }
        self.write(&graph, root, Directory::open(dest, true)?)
    }
    fn write(&self, graph: &Graph, id: BlobId, dir: Directory) -> Result<()> {
        let tree = &graph.trees[&id];
        for (entry, name) in tree.entries.iter().zip(self.target.names(tree)) {
            let id = entry.content().id();
            let parts = match entry.content() {
                TreeContent::Subtree(_) => {
                    self.write(graph, id, dir.child(&name, true)?)?;
                    continue;
                }
                TreeContent::Chunked { .. } => graph.chunks[&id].chunks(),
                TreeContent::File { .. } => std::slice::from_ref(&id),
            };
            let mut file = dir.file(&name, true)?;
            for part in parts {
                let len = graph.leaves[part];
                let copied = std::io::copy(&mut self.cas.open(*part)?.take(len), &mut file)?;
                ensure!(copied == len, "short CAS read");
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn portable_names_are_stable_and_unique() -> Result<()> {
        let mut names = vec![
            "Makefile",
            "makefile",
            "CON.txt",
            "a<>:\"|?*\x01. ",
            "e\u{301}.txt",
            "é.txt",
            "PRN",
            ".  ",
            "LPT9.exe",
            "x.",
            "X",
        ];
        names.sort_unstable();
        let tmp = tempfile::tempdir()?;
        let cas = Cas::new(tmp.path())?;
        let tree = TreeManifest {
            entries: names
                .iter()
                .map(|s| {
                    TreeEntry::new(
                        vec![s.to_string()],
                        TreeContent::File {
                            blob: BlobId::digest(s.as_bytes()),
                            size: s.len() as u64,
                        },
                    )
                })
                .collect::<Result<_, _>>()?,
        };
        for name in &names {
            cas.import(name.as_bytes())?;
        }
        let root = cas.import(encode_tree(&tree)?.as_slice())?;
        for target in [Target::Windows, Target::Android] {
            let out = target.names(&tree);
            assert_eq!(out, target.names(&tree));
            assert_eq!(
                out.iter()
                    .map(|n| target.key(n))
                    .collect::<HashSet<_>>()
                    .len(),
                names.len()
            );
            let dest = tmp.path().join(format!("{target:?}"));
            TreeMaterializer { cas: &cas, target }.materialize(root, &dest)?;
            for (name, raw) in out.iter().zip(&names) {
                crate::files::check_name(name)?;
                assert_eq!(std::fs::read(dest.join(name))?, raw.as_bytes());
            }
            assert!(out.contains(&"_CON.txt".to_string()));
            assert!(out.contains(&"Makefile".to_string()));
            assert!(
                out.iter()
                    .any(|n| n.starts_with("makefile__sc_") && n.len() == 17)
            );
            assert!(
                out.iter()
                    .any(|n| n.starts_with("é__sc_") && n.ends_with(".txt"))
            );
            assert_eq!(target.clean("x/\\*?. "), "x____");
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn no_follow_and_no_overwrite() -> Result<()> {
        use std::{fs, os::unix::fs::symlink};
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let cas = Cas::new(root)?;
        fs::create_dir(root.join("src"))?;
        fs::write(root.join("src/ok"), b"source")?;
        symlink(root, root.join("src/absolute"))?;
        symlink("../blobs", root.join("src/outside"))?;
        let scanned = scan(&cas, &root.join("src"))?;
        assert_eq!(scanned.skipped.len(), 2);
        let id = descriptor(&scanned.item)?.0;
        let writer = TreeMaterializer {
            cas: &cas,
            target: Target::Unix,
        };
        symlink(root, root.join("escape"))?;
        assert!(scan(&cas, &root.join("escape/")).is_err());
        assert!(writer.materialize(id, &root.join("escape/")).is_err());
        assert!(!root.join("ok").exists());
        fs::create_dir(root.join("occupied"))?;
        symlink("../outside", root.join("occupied/ok"))?;
        assert!(writer.materialize(id, &root.join("occupied")).is_err());
        assert!(!root.join("outside").exists());
        fs::create_dir(root.join("src/child"))?;
        fs::write(root.join("src/child/data"), b"inside")?;
        let nested = descriptor(&scan(&cas, &root.join("src"))?.item)?.0;
        symlink(root, root.join("occupied/child"))?;
        assert!(writer.materialize(nested, &root.join("occupied")).is_err());
        assert!(!root.join("data").exists());
        writer.materialize(id, &root.join("dest"))?;
        fs::write(root.join("dest/ok"), b"preserved")?;
        assert!(writer.materialize(id, &root.join("dest")).is_err());
        assert_eq!(fs::read(root.join("dest/ok"))?, b"preserved");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn symlink_ancestors_are_allowed_for_scan_and_materialization() -> Result<()> {
        use std::{fs, os::unix::fs::symlink};
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let cas = Cas::new(root)?;
        fs::create_dir_all(root.join("private/source/sub"))?;
        fs::write(root.join("private/source/sub/file"), b"content")?;
        symlink("private", root.join("alias"))?;
        let scanned = scan(&cas, &root.join("alias/source"))?;
        let id = descriptor(&scanned.item)?.0;
        let writer = TreeMaterializer {
            cas: &cas,
            target: Target::Unix,
        };
        for path in ["alias/out", "alias/created/nested"] {
            writer.materialize(id, &root.join(path))?;
            assert_eq!(fs::read(root.join(path).join("sub/file"))?, b"content");
            assert_eq!(
                scan(&cas, &root.join(path))?.item.item_id(),
                scanned.item.item_id()
            );
        }
        Ok(())
    }
}
