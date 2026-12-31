//! Local admission and remote file offers share the same opt-in limits.
use super::*;

const RECEIVE_PREFIX: &str = "syncclip-receive-";

fn real_directory(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    meta.is_dir()
}

#[derive(Default)]
pub(super) struct Clipboard {
    home: PathBuf,
    pub(super) generation: AtomicU64,
    limits: std::sync::Mutex<Option<Limits>>,
}
impl Clipboard {
    pub(super) fn new(root: &Path, encrypted: bool) -> Result<Self> {
        let clipboard = Self {
            home: std::path::absolute(root)?,
            ..Default::default()
        };
        if !encrypted {
            // Only our own receive directories can be left by an interrupted paste.
            for entry in clipboard.staging()?.read_dir()? {
                let entry = entry?;
                if entry
                    .file_name()
                    .as_encoded_bytes()
                    .starts_with(RECEIVE_PREFIX.as_bytes())
                    && real_directory(&entry.metadata()?)
                    && let Err(e) = std::fs::remove_dir_all(entry.path())
                {
                    eprintln!("retire clipboard cache: {e}");
                }
            }
        }
        Ok(clipboard)
    }

    fn staging(&self) -> Result<PathBuf> {
        let path = self.home.join("staging");
        sc_storage::private_dir(&path)?;
        ensure!(
            real_directory(&path.symlink_metadata()?),
            "unsafe staging directory"
        );
        Ok(path)
    }

    fn limits(&self) -> Option<Limits> {
        *self.limits.lock().expect("clipboard limits")
    }
}

impl Client {
    pub fn configure_files(&self, limits: Option<Limits>) {
        *self.clipboard.limits.lock().expect("clipboard limits") = limits;
        self.clipboard_changed();
    }

    /// Called for every native ownership change, even for ignored data or CUT.
    pub fn clipboard_changed(&self) {
        self.clipboard.generation.fetch_add(1, Ordering::AcqRel);
    }

    pub fn current_file(&self, file: &ClipboardFile) -> bool {
        let s = self.status.borrow();
        s.head == Some(file.owner)
            && s.head_rev == file.head_rev
            && s.pending == 0
            && !self.requests.is_closed()
            && self.clipboard.generation.load(Ordering::Acquire) == file.generation
            && self
                .clipboard
                .limits()
                .is_some_and(|l| !file.directory || l.max_depth > 0)
    }

    pub async fn receive_file(&self, file: &mut ClipboardFile) -> Result<tempfile::TempDir> {
        ensure!(
            !self.encrypted(),
            "automatic file materialization unavailable in encrypted spaces"
        );
        ensure!(self.current_file(file), "clipboard changed");
        files::check_name(file.path.to_str().context("file name")?)?;
        let mut builder = tempfile::Builder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let dir = builder
            .prefix(RECEIVE_PREFIX)
            .tempdir_in(self.clipboard.staging()?)?;
        sc_storage::private_dir(dir.path())?;
        self.request(Command::Receive(file.clone(), dir.path().to_owned()))
            .await?;
        ensure!(self.current_file(file), "clipboard changed");
        file.path = dir.path().join(&file.path);
        Ok(dir)
    }

    pub(super) async fn admit_path(&self, path: PathBuf) -> Result<Option<(Command, u64, Limits)>> {
        let Some(mut limits) = self.clipboard.limits() else {
            return Ok(None);
        };
        let generation = self.clipboard.generation.load(Ordering::Acquire);
        let clipboard = self.clipboard.clone();
        let encrypted = self.encrypted();
        Ok(tokio::task::spawn_blocking(move || {
            let is_dir = path.symlink_metadata().ok()?.is_dir();
            if is_dir && (encrypted || limits.max_depth == 0) {
                return None;
            }
            if !is_dir {
                limits.max_total_bytes = limits.max_file_bytes;
            }
            if !matches!(preflight(&path,&clipboard.home,limits,&Default::default()),
                PreflightOutcome::Ready { is_directory,.. } if is_directory==is_dir)
            {
                return None;
            }
            // Exclude the private state tree even before staging exists.
            let source = path.canonicalize().ok()?;
            let private = clipboard.home.canonicalize().ok()?;
            if source.starts_with(&private)
                || private.starts_with(&source)
                || clipboard.generation.load(Ordering::Acquire) != generation
            {
                return None;
            }
            let command = if is_dir {
                Command::PushDir(path)
            } else {
                Command::PushFile(path)
            };
            Some((command, generation, limits))
        })
        .await?)
    }
}

impl Actor {
    pub(super) fn file_offer(&self, id: ItemId, item: &ClipItem) -> Result<Option<ClipboardFile>> {
        if self.core.vault.is_some() {
            return Ok(None);
        }
        let Some(limits) = self.clipboard.limits() else {
            return Ok(None);
        };
        let Some(name) = item
            .title
            .as_deref()
            .filter(|name| files::check_name(name).is_ok())
        else {
            return Ok(None);
        };
        let directory = tree::descriptor(item).is_ok();
        if directory {
            if limits.max_depth == 0 {
                return Ok(None);
            }
        } else if !files::descriptor(item).is_ok_and(|(_, size)| size <= limits.max_file_bytes) {
            return Ok(None);
        }
        Ok(Some(ClipboardFile {
            owner: id,
            head_rev: self.core.state()?.head_rev,
            generation: self.clipboard.generation.load(Ordering::Acquire),
            directory,
            path: name.into(),
        }))
    }
}

impl Session {
    pub(super) fn receive_file(
        &mut self,
        actor: &Actor,
        file: ClipboardFile,
        dir: PathBuf,
        reply: Reply,
    ) {
        // Rebuild from the authoritative item on the single writer. Both the
        // name and the transfer limits can have changed since the offer.
        let selected = (|| -> Result<_> {
            ensure!(
                actor.core.head()? == Some(file.owner),
                "clipboard head changed"
            );
            let item = actor.core.item(file.owner)?;
            ensure!(
                actor.file_offer(file.owner, &item)?.as_ref() == Some(&file),
                "clipboard changed"
            );
            actor.clipboard.limits().context("file sync disabled")
        })();
        match selected {
            Err(e) => {
                let _ = reply.send(Err(e));
            }
            Ok(limits) if file.directory => {
                self.pull_tree(actor, dir.join(file.path), reply, Some(limits))
            }
            Ok(_) => self.pull_file(actor, dir, reply),
        }
    }
}
