use rustix::process::getuid;
use std::{
    fs::{self, DirBuilder, File, TryLockError},
    io,
    os::{
        fd::{AsFd, BorrowedFd},
        unix::{
            fs::{DirBuilderExt, MetadataExt},
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
};

pub struct Listener {
    socket: UnixListener,
    _endpoint: Endpoint,
}

// Keep the lock file in place across restarts. Unlink the socket while the
// lock is still held so an exiting listener cannot remove its successor.
struct Endpoint {
    path: PathBuf,
    _lock: File,
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn socket_path(dir: &Path) -> io::Result<PathBuf> {
    let meta = fs::symlink_metadata(dir)?;
    if !meta.is_dir() || meta.uid() != getuid().as_raw() || meta.mode() & 0o777 != 0o700 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "expected a private 0700 IPC directory",
        ));
    }
    Ok(dir.join("control.sock"))
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn peer_uid(fd: BorrowedFd<'_>) -> io::Result<u32> {
    Ok(rustix::net::sockopt::socket_peercred(fd)?.uid.as_raw())
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn peer_uid(fd: BorrowedFd<'_>) -> io::Result<u32> {
    use std::os::fd::AsRawFd;
    let (mut uid, mut gid) = (0, 0);
    // SAFETY: The borrowed socket is live and both output pointers are valid.
    if unsafe { libc::getpeereid(fd.as_raw_fd(), &mut uid, &mut gid) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(uid)
}

fn verified<T: AsFd>(stream: T) -> io::Result<T> {
    if peer_uid(stream.as_fd())? != getuid().as_raw() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "IPC peer UID mismatch",
        ));
    }
    Ok(stream)
}

impl Listener {
    pub fn bind(directory: impl AsRef<Path>) -> io::Result<Self> {
        let dir = directory.as_ref();
        match DirBuilder::new().mode(0o700).create(dir) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            result => result?,
        }
        let path = socket_path(dir)?;
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join("control.lock"))?;
        lock.try_lock().map_err(|err| match err {
            TryLockError::WouldBlock => io::Error::from(io::ErrorKind::AddrInUse),
            TryLockError::Error(err) => err,
        })?;
        match fs::remove_file(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            result => result?,
        }
        let socket = UnixListener::bind(&path)?;
        Ok(Self {
            socket,
            _endpoint: Endpoint { path, _lock: lock },
        })
    }

    pub fn accept(&self) -> io::Result<UnixStream> {
        verified(self.socket.accept()?.0)
    }
}

pub fn connect(directory: impl AsRef<Path>) -> io::Result<UnixStream> {
    verified(UnixStream::connect(socket_path(directory.as_ref())?)?)
}

#[cfg(feature = "tokio")]
pub struct AsyncListener {
    socket: tokio::net::UnixListener,
    _endpoint: Endpoint,
}

#[cfg(feature = "tokio")]
impl AsyncListener {
    pub fn bind(directory: impl AsRef<Path>) -> io::Result<Self> {
        let Listener { socket, _endpoint } = Listener::bind(directory)?;
        socket.set_nonblocking(true)?;
        Ok(Self {
            socket: tokio::net::UnixListener::from_std(socket)?,
            _endpoint,
        })
    }

    pub async fn accept(&self) -> io::Result<tokio::net::UnixStream> {
        verified(self.socket.accept().await?.0)
    }
}

#[cfg(feature = "tokio")]
pub async fn connect_async(directory: impl AsRef<Path>) -> io::Result<tokio::net::UnixStream> {
    verified(tokio::net::UnixStream::connect(socket_path(directory.as_ref())?).await?)
}
