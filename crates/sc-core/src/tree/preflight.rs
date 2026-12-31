//! Metadata-only clipboard admission. Never opens a leaf or constructs a CAS.
//! The budget is cooperative between filesystem operations (run off the UI
//! thread). A later import must still recheck type, limits and generation.
use std::{
    io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub max_file_bytes: u64,
    pub max_total_bytes: u64,
    /// Count every directory entry, including directories and ignored nodes.
    pub max_entries: usize,
    /// The selected directory is level zero, its children are level one.
    pub max_depth: usize,
    pub budget: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_file_bytes: 16 << 20,
            max_total_bytes: 32 << 20,
            max_entries: 256,
            max_depth: 8,
            budget: Duration::from_millis(250),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfirmationReason {
    FileSize,
    TotalSize,
    Entries,
    Depth,
    Time,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkipReason {
    LinkOrReparsePoint,
    SpecialFile,
    CloudPlaceholder,
    Staging,
    Io(io::ErrorKind),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreflightOutcome {
    Ready {
        files: usize,
        total_bytes: u64,
        is_directory: bool,
    },
    NeedsConfirmation {
        reason: ConfirmationReason,
        scanned_files: usize,
        scanned_bytes: u64,
    },
    Skipped(SkipReason),
    Cancelled,
}

type ScanResult<T = ()> = Result<T, PreflightOutcome>;

impl From<io::Error> for PreflightOutcome {
    fn from(e: io::Error) -> Self {
        Self::Skipped(SkipReason::Io(e.kind()))
    }
}

enum Node {
    Dir,
    File(u64),
    Skip(SkipReason),
}

struct Scan<'a> {
    limits: Limits,
    cancel: &'a AtomicBool,
    elapsed: &'a dyn Fn() -> Duration,
    files: usize,
    bytes: u64,
    entries: usize,
}

/// Pass `&cancel` for an `Arc<AtomicBool>` shared with clipboard monitoring.
/// A directory containing staging or a placeholder is skipped as a whole:
/// a subsequent tree::scan would otherwise import that excluded content.
pub fn preflight(
    path: &Path,
    sc_home: &Path,
    limits: Limits,
    cancel: &AtomicBool,
) -> PreflightOutcome {
    let start = Instant::now();
    scan(path, sc_home, limits, cancel, &|| start.elapsed())
}

fn scan(
    path: &Path,
    sc_home: &Path,
    limits: Limits,
    cancel: &AtomicBool,
    elapsed: &dyn Fn() -> Duration,
) -> PreflightOutcome {
    let mut scan = Scan {
        limits,
        cancel,
        elapsed,
        files: 0,
        bytes: 0,
        entries: 0,
    };
    match scan.visit(path, sc_home) {
        Ok(is_directory) => PreflightOutcome::Ready {
            files: scan.files,
            total_bytes: scan.bytes,
            is_directory,
        },
        Err(outcome) => outcome,
    }
}

impl Scan<'_> {
    fn confirm(&self, reason: ConfirmationReason) -> PreflightOutcome {
        PreflightOutcome::NeedsConfirmation {
            reason,
            scanned_files: self.files,
            scanned_bytes: self.bytes,
        }
    }

    fn check_cancel(&self) -> ScanResult {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(PreflightOutcome::Cancelled);
        }
        Ok(())
    }

    fn check(&self) -> ScanResult {
        self.check_cancel()?;
        if (self.elapsed)() >= self.limits.budget {
            return Err(self.confirm(ConfirmationReason::Time));
        }
        Ok(())
    }

    fn visit(&mut self, path: &Path, sc_home: &Path) -> ScanResult<bool> {
        self.check()?;
        // Like Directory::open, remove trailing separators before NOFOLLOW.
        let path: PathBuf = path.components().collect();
        let node = native::root(&path)?;
        self.check()?;
        if let Node::Skip(reason) = node {
            return Err(PreflightOutcome::Skipped(reason));
        }
        match sc_home.join("staging").canonicalize() {
            Ok(staging) => {
                self.check()?;
                let source = path.canonicalize()?;
                if source.starts_with(&staging) || staging.starts_with(source) {
                    return Err(PreflightOutcome::Skipped(SkipReason::Staging));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        self.check()?;
        let is_directory = matches!(node, Node::Dir);
        if let Node::File(size) = node {
            self.file(size)?;
        } else {
            native::walk(self, &path)?;
        }
        // No further I/O is necessary. Keep a completed result at the deadline.
        self.check_cancel()?;
        Ok(is_directory)
    }

    fn entry(&mut self, depth: usize) -> ScanResult {
        self.check()?;
        if self.entries >= self.limits.max_entries {
            return Err(self.confirm(ConfirmationReason::Entries));
        }
        if depth > self.limits.max_depth.min(sc_model::MAX_DEPTH) {
            return Err(self.confirm(ConfirmationReason::Depth));
        }
        self.entries += 1;
        Ok(())
    }

    fn descend(&mut self, node: Node) -> ScanResult<bool> {
        self.check()?;
        match node {
            Node::Dir => return Ok(true),
            Node::File(size) => self.file(size)?,
            Node::Skip(SkipReason::LinkOrReparsePoint | SkipReason::SpecialFile) => {}
            Node::Skip(reason) => return Err(PreflightOutcome::Skipped(reason)),
        }
        Ok(false)
    }

    fn file(&mut self, size: u64) -> ScanResult {
        self.files += 1;
        let sum = self.bytes.checked_add(size);
        self.bytes = sum.unwrap_or(u64::MAX);
        if size > self.limits.max_file_bytes {
            return Err(self.confirm(ConfirmationReason::FileSize));
        }
        if sum.is_none() || self.bytes > self.limits.max_total_bytes {
            return Err(self.confirm(ConfirmationReason::TotalSize));
        }
        Ok(())
    }
}

#[cfg(unix)]
mod native {
    use super::*;
    use rustix::{
        fd::OwnedFd,
        fs::{AtFlags, CWD, Dir, FileType, Mode, OFlags, Stat, openat, statat},
    };

    impl From<rustix::io::Errno> for PreflightOutcome {
        fn from(e: rustix::io::Errno) -> Self {
            io::Error::from(e).into()
        }
    }

    fn classify(stat: Stat) -> Node {
        #[cfg(target_os = "macos")]
        if stat.st_flags & 0x4000_0000 != 0 {
            // SF_DATALESS
            return Node::Skip(SkipReason::CloudPlaceholder);
        }
        match FileType::from_raw_mode(stat.st_mode) {
            FileType::RegularFile => Node::File(u64::try_from(stat.st_size).unwrap_or(0)),
            FileType::Directory => Node::Dir,
            FileType::Symlink => Node::Skip(SkipReason::LinkOrReparsePoint),
            _ => Node::Skip(SkipReason::SpecialFile),
        }
    }

    pub(super) fn root(path: &Path) -> ScanResult<Node> {
        Ok(classify(statat(CWD, path, AtFlags::SYMLINK_NOFOLLOW)?))
    }

    // Directory::list collects and sorts the entire directory. Stream the
    // same descriptor-relative no-follow operations with budget checks.
    const READ_DIR: OFlags = OFlags::RDONLY
        .union(OFlags::DIRECTORY)
        .union(OFlags::NOFOLLOW)
        .union(OFlags::CLOEXEC)
        .union(OFlags::NONBLOCK);

    pub(super) fn walk(scan: &mut Scan<'_>, path: &Path) -> ScanResult {
        visit(scan, openat(CWD, path, READ_DIR, Mode::empty())?, 1)
    }

    fn visit(scan: &mut Scan<'_>, fd: OwnedFd, depth: usize) -> ScanResult {
        scan.check()?;
        let mut iter = Dir::read_from(&fd)?;
        loop {
            scan.check()?;
            let Some(entry) = iter.next() else {
                return Ok(());
            };
            let entry = entry?;
            let name = entry.file_name();
            if matches!(name.to_bytes(), b"." | b"..") {
                continue;
            }
            scan.entry(depth)?;
            let child = statat(&fd, name, AtFlags::SYMLINK_NOFOLLOW)?;
            if scan.descend(classify(child))? {
                visit(scan, openat(&fd, name, READ_DIR, Mode::empty())?, depth + 1)?;
            }
        }
    }
}

#[cfg(any(windows, test))]
pub(crate) fn windows_skip(attrs: u32) -> Option<SkipReason> {
    const REPARSE_POINT: u32 = 0x400;
    const OFFLINE: u32 = 0x1000;
    const RECALL_ON_OPEN: u32 = 0x0004_0000;
    const RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
    if attrs & (OFFLINE | RECALL_ON_OPEN | RECALL_ON_DATA_ACCESS) != 0 {
        Some(SkipReason::CloudPlaceholder)
    } else {
        (attrs & REPARSE_POINT != 0).then_some(SkipReason::LinkOrReparsePoint)
    }
}

#[cfg(windows)]
mod native {
    use super::*;
    use std::{fs, os::windows::fs::MetadataExt};

    fn classify(meta: fs::Metadata) -> Node {
        if let Some(reason) = windows_skip(meta.file_attributes()) {
            Node::Skip(reason)
        } else if meta.is_dir() {
            Node::Dir
        } else if meta.is_file() {
            Node::File(meta.len())
        } else {
            Node::Skip(SkipReason::SpecialFile)
        }
    }

    pub(super) fn root(path: &Path) -> ScanResult<Node> {
        Ok(classify(path.symlink_metadata()?))
    }

    pub(super) fn walk(scan: &mut Scan<'_>, path: &Path) -> ScanResult {
        visit(scan, path, 1)
    }

    fn visit(scan: &mut Scan<'_>, path: &Path, depth: usize) -> ScanResult {
        // Recheck the directory itself before descending, just as Directory::open does.
        match root(path)? {
            Node::Dir => {}
            Node::Skip(reason) => return Err(PreflightOutcome::Skipped(reason)),
            Node::File(_) => return Err(PreflightOutcome::Skipped(SkipReason::SpecialFile)),
        }
        scan.check()?;
        let mut iter = fs::read_dir(path)?;
        loop {
            scan.check()?;
            let Some(entry) = iter.next() else {
                return Ok(());
            };
            let entry = entry?;
            scan.entry(depth)?;
            if scan.descend(classify(entry.metadata()?))? {
                visit(scan, &entry.path(), depth + 1)?;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{PreflightOutcome::*, *};
    use std::{fs, sync::Arc};

    fn run(path: &Path, limits: Limits) -> PreflightOutcome {
        scan(path, path, limits, &AtomicBool::new(false), &|| {
            Duration::ZERO
        })
    }

    #[test]
    fn ready_exact_bounds_and_no_side_effects() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let file = root.join("a");
        fs::write(&file, b"abc")?;
        let limits = Limits {
            max_file_bytes: 3,
            max_total_bytes: 6,
            max_entries: 3,
            max_depth: 2,
            ..Limits::default()
        };
        assert_eq!(
            scan(&file, root, limits, &AtomicBool::new(false), &|| {
                Duration::ZERO
            }),
            Ready {
                files: 1,
                total_bytes: 3,
                is_directory: false
            }
        );
        fs::create_dir(root.join("b"))?;
        fs::write(root.join("b/c"), b"123")?;
        assert_eq!(
            run(root, limits),
            Ready {
                files: 2,
                total_bytes: 6,
                is_directory: true
            }
        );
        assert_eq!(root.read_dir()?.count(), 2);
        Ok(())
    }

    #[test]
    fn size_count_and_depth_limits() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        fs::write(root.join("a"), b"abc")?;
        fs::write(root.join("b"), b"123")?;
        for (limits, expected, count) in [
            (
                Limits {
                    max_file_bytes: 2,
                    ..Limits::default()
                },
                ConfirmationReason::FileSize,
                1,
            ),
            (
                Limits {
                    max_total_bytes: 5,
                    ..Limits::default()
                },
                ConfirmationReason::TotalSize,
                2,
            ),
            (
                Limits {
                    max_entries: 1,
                    ..Limits::default()
                },
                ConfirmationReason::Entries,
                1,
            ),
        ] {
            assert_eq!(
                run(root, limits),
                NeedsConfirmation {
                    reason: expected,
                    scanned_files: count,
                    scanned_bytes: count as u64 * 3
                }
            );
        }
        fs::create_dir_all(root.join("1/2/3/4/5/6/7/8/9"))?;
        assert!(matches!(
            run(root, Limits::default()),
            NeedsConfirmation {
                reason: ConfirmationReason::Depth,
                ..
            }
        ));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn oversize_leaf_needs_only_metadata() -> io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("unreadable");
        let size = (16 << 20) + 1;
        fs::File::create(&path)?.set_len(size)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000))?;
        assert_eq!(
            scan(
                &path,
                tmp.path(),
                Limits::default(),
                &AtomicBool::new(false),
                &|| Duration::ZERO
            ),
            NeedsConfirmation {
                reason: ConfirmationReason::FileSize,
                scanned_files: 1,
                scanned_bytes: size,
            }
        );
        Ok(())
    }

    #[test]
    fn skips_staging_and_its_ancestors() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let home = tmp.path();
        let staging = home.join("staging");
        fs::create_dir(&staging)?;
        let file = staging.join("self");
        fs::write(&file, b"materialized")?;
        for path in [home, &staging, &file] {
            assert_eq!(
                scan(
                    path,
                    home,
                    Limits::default(),
                    &AtomicBool::new(false),
                    &|| Duration::ZERO
                ),
                Skipped(SkipReason::Staging)
            );
        }
        Ok(())
    }

    #[test]
    fn completed_leaf_keeps_its_result_at_deadline_unless_cancelled() -> io::Result<()> {
        use std::cell::Cell;
        let tmp = tempfile::tempdir()?;
        let file = tmp.path().join("item");
        fs::write(&file, b"ok")?;
        let limits = Limits::default();
        for cancel_at_end in [false, true] {
            let cancel = AtomicBool::new(false);
            let checks = Cell::new(0);
            let result = scan(&file, tmp.path(), limits, &cancel, &|| {
                checks.set(checks.get() + 1);
                // The third check is the last one before accounting for the leaf.
                if checks.get() == 3 {
                    cancel.store(cancel_at_end, Ordering::Relaxed);
                }
                if checks.get() > 3 {
                    limits.budget
                } else {
                    Duration::ZERO
                }
            });
            if cancel_at_end {
                assert_eq!(result, Cancelled);
            } else {
                assert_eq!(
                    result,
                    Ready {
                        files: 1,
                        total_bytes: 2,
                        is_directory: false
                    }
                );
            }
        }
        Ok(())
    }

    #[test]
    fn cancellation_and_deadline_are_checked_while_streaming() -> io::Result<()> {
        use std::cell::Cell;
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        for n in 0..20 {
            fs::write(root.join(n.to_string()), b"x")?;
        }
        let cancel = Arc::new(AtomicBool::new(true));
        assert_eq!(preflight(root, root, Limits::default(), &cancel), Cancelled);
        cancel.store(false, Ordering::Relaxed);
        let calls = Cell::new(0);
        let limits = Limits::default();
        let result = scan(root, root, limits, &cancel, &|| {
            calls.set(calls.get() + 1);
            if calls.get() == 24 {
                limits.budget
            } else {
                Duration::ZERO
            }
        });
        assert!(matches!(
            result,
            NeedsConfirmation {
                reason: ConfirmationReason::Time,
                scanned_files: 1..=19,
                ..
            }
        ));
        let result = scan(root, root, limits, &cancel, &|| {
            calls.set(calls.get() + 1);
            if calls.get() == 48 {
                cancel.store(true, Ordering::Relaxed);
            }
            Duration::ZERO
        });
        assert_eq!(result, Cancelled);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn links_and_special_nodes_are_never_opened() -> anyhow::Result<()> {
        use std::os::unix::{fs::symlink, net::UnixListener};
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let link = root.join("back");
        symlink(root, &link)?;
        let socket = root.join("socket");
        let _listener = UnixListener::bind(&socket)?;
        rustix::fs::mkfifoat(rustix::fs::CWD, root.join("pipe"), rustix::fs::Mode::RUSR)?;
        fs::write(root.join("ok"), b"ok")?;
        let check = |p: &Path| {
            scan(p, root, Limits::default(), &AtomicBool::new(false), &|| {
                Duration::ZERO
            })
        };
        assert_eq!(
            check(&link.join("")),
            Skipped(SkipReason::LinkOrReparsePoint)
        );
        assert_eq!(check(&socket), Skipped(SkipReason::SpecialFile));
        assert_eq!(
            check(root),
            Ready {
                files: 1,
                total_bytes: 2,
                is_directory: true
            }
        );
        Ok(())
    }

    #[test]
    fn cloud_attributes_take_priority_over_reparse_points() {
        for attrs in [0x1000, 0x0004_0000, 0x0004_0400, 0x0040_0000, 0x0040_0400] {
            assert_eq!(windows_skip(attrs), Some(SkipReason::CloudPlaceholder));
        }
        assert_eq!(windows_skip(0x400), Some(SkipReason::LinkOrReparsePoint));
        assert_eq!(windows_skip(0x80), None);
    }
}
