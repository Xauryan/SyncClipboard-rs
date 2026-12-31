//! Unix never resolves a child relative to an unpinned pathname.
use anyhow::{Result, ensure};
use std::{fs::File, path::Path};

#[cfg(unix)]
mod native {
    use super::*;
    use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, mkdirat, open, openat, statat};
    use rustix::io::Errno;
    use std::os::unix::fs::DirBuilderExt;

    const READ: OFlags = OFlags::RDONLY
        .union(OFlags::NOFOLLOW)
        .union(OFlags::CLOEXEC)
        .union(OFlags::NONBLOCK);
    pub struct Directory(File);
    impl Directory {
        pub fn open(path: &Path, create: bool) -> Result<Self> {
            // Let the OS resolve ancestors such as macOS /var and /tmp. Strip
            // trailing separators so NOFOLLOW always protects the root itself.
            let path: std::path::PathBuf = path.components().collect();
            let flags = READ | OFlags::DIRECTORY;
            if create && let Some(name) = path.file_name() {
                let parent = path
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or(Path::new("."));
                std::fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(parent)?;
                let base = open(parent, flags - OFlags::NOFOLLOW, Mode::empty())?;
                if let Err(e) = mkdirat(&base, name, Mode::RWXU)
                    && e != Errno::EXIST
                {
                    return Err(e.into());
                }
                return Ok(Self(openat(&base, name, flags, Mode::empty())?.into()));
            }
            Ok(Self(open(&path, flags, Mode::empty())?.into()))
        }

        pub fn list(&self) -> Result<Vec<(String, Option<bool>)>> {
            let mut out = Vec::new();
            for entry in Dir::read_from(&self.0)? {
                let entry = entry?;
                let name = entry.file_name().to_str()?;
                if matches!(name, "." | "..") {
                    continue;
                }
                let stat = statat(&self.0, name, AtFlags::SYMLINK_NOFOLLOW)?;
                #[cfg(target_os = "macos")]
                ensure!(stat.st_flags & 0x4000_0000 == 0, "cloud placeholder");
                let kind = match FileType::from_raw_mode(stat.st_mode) {
                    FileType::Directory => Some(true),
                    FileType::RegularFile => Some(false),
                    _ => None,
                };
                out.push((name.to_owned(), kind));
                ensure!(
                    out.len() <= sc_model::TREE_ENTRIES as usize,
                    "directory too large"
                );
            }
            out.sort_unstable();
            Ok(out)
        }

        pub fn child(&self, name: &str, create: bool) -> Result<Self> {
            if create {
                mkdirat(&self.0, name, Mode::RWXU)?;
            }
            Ok(Self(
                openat(&self.0, name, READ | OFlags::DIRECTORY, Mode::empty())?.into(),
            ))
        }

        pub fn file(&self, name: &str, create: bool) -> Result<File> {
            let flags = if create {
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC
            } else {
                READ
            };
            Ok(openat(&self.0, name, flags, Mode::RUSR | Mode::WUSR)?.into())
        }
    }
}

#[cfg(windows)]
mod native {
    use super::*;
    use std::{
        fs,
        os::windows::fs::{MetadataExt, OpenOptionsExt},
        path::PathBuf,
    };
    const REPARSE: u32 = 0x400;
    pub struct Directory(PathBuf);
    impl Directory {
        pub fn open(path: &Path, create: bool) -> Result<Self> {
            if create {
                fs::create_dir_all(path)?;
            }
            let meta = path.symlink_metadata()?;
            ensure!(
                meta.is_dir() && meta.file_attributes() & REPARSE == 0,
                "unsafe directory"
            );
            // canonicalize returns a verbatim \\?\ path on Windows.
            Ok(Self(path.canonicalize()?))
        }
        pub fn list(&self) -> Result<Vec<(String, Option<bool>)>> {
            let mut out = Vec::new();
            for entry in fs::read_dir(&self.0)? {
                let entry = entry?;
                let m = entry.metadata()?;
                ensure!(
                    super::super::preflight::windows_skip(m.file_attributes())
                        != Some(super::super::preflight::SkipReason::CloudPlaceholder),
                    "cloud placeholder"
                );
                let name = entry
                    .file_name()
                    .into_string()
                    .map_err(|_| anyhow::anyhow!("expected UTF-8"))?;
                out.push((
                    name,
                    (m.file_attributes() & REPARSE == 0).then_some(m.is_dir()),
                ));
                ensure!(
                    out.len() <= sc_model::TREE_ENTRIES as usize,
                    "directory too large"
                );
            }
            out.sort_unstable();
            Ok(out)
        }
        pub fn child(&self, name: &str, create: bool) -> Result<Self> {
            let path = self.0.join(name);
            if create {
                fs::create_dir(&path)?;
            }
            Self::open(&path, false)
        }
        pub fn file(&self, name: &str, create: bool) -> Result<File> {
            let mut options = File::options();
            options.share_mode(1).custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
            let file = options
                .read(!create)
                .write(create)
                .create_new(create)
                .open(self.0.join(name))?;
            ensure!(
                file.metadata()?.file_attributes() & REPARSE == 0,
                "reparse point"
            );
            Ok(file)
        }
    }
}
pub(super) use native::Directory;
