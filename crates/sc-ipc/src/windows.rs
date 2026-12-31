//! One pending OVERLAPPED instance and independent accepted connections.
//! Both synchronous and asynchronous clients verify the server's owner SID.
use std::{
    fs::{File, OpenOptions},
    io,
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    ptr::{addr_of_mut, null_mut},
};
#[cfg(feature = "tokio")]
use tokio::net::windows::named_pipe::{
    ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::{
        Authorization::{GetSecurityInfo, SE_KERNEL_OBJECT},
        *,
    },
    Storage::FileSystem::{FILE_GENERIC_READ, FILE_WRITE_DATA, SECURITY_IDENTIFICATION},
    System::Threading::{GetCurrentProcess, OpenProcessToken},
};

fn pipe_name(name: &str) -> io::Result<String> {
    if name.is_empty() || name.contains(['/', '\\', '\0']) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid local pipe name",
        ));
    }
    Ok(format!(r"\\.\pipe\syncclip-{name}"))
}

#[repr(C)]
struct User {
    header: TOKEN_USER,
    sid: [u8; SECURITY_MAX_SID_SIZE as usize],
}

fn current_user() -> io::Result<Box<User>> {
    // GetTokenInformation stores a pointer into its own buffer. Keep it stable.
    let mut user = Box::new(User {
        header: TOKEN_USER::default(),
        sid: [0; SECURITY_MAX_SID_SIZE as usize],
    });
    let mut token = null_mut();
    let mut len = size_of::<User>() as u32;
    // SAFETY: The token handle is owned once and the aligned output buffer
    // holds a TOKEN_USER and the maximum possible SID.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = OwnedHandle::from_raw_handle(token);
        if GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            addr_of_mut!(*user).cast(),
            len,
            &mut len,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(user)
}

#[cfg(feature = "tokio")]
pub struct Listener {
    name: String,
    pending: tokio::sync::Mutex<NamedPipeServer>,
}

#[cfg(feature = "tokio")]
impl Listener {
    pub fn bind(name: &str) -> io::Result<Self> {
        let name = pipe_name(name)?;
        let first = create_instance(&name, true)?;
        Ok(Self {
            name,
            pending: tokio::sync::Mutex::new(first),
        })
    }

    pub async fn accept(&self) -> io::Result<NamedPipeServer> {
        let mut pending = self.pending.lock().await;
        pending.connect().await?;
        // Keep the name occupied even if the caller immediately drops its connection.
        let next = create_instance(&self.name, false)?;
        Ok(std::mem::replace(&mut *pending, next))
    }
}

#[cfg(feature = "tokio")]
fn create_instance(name: &str, first: bool) -> io::Result<NamedPipeServer> {
    use windows_sys::Win32::{
        Storage::FileSystem::FILE_GENERIC_WRITE,
        System::SystemServices::SECURITY_DESCRIPTOR_REVISION,
    };
    let user = current_user()?;
    let sid = user.header.User.Sid;
    let mut acl = [0u32;
        (size_of::<ACL>() + size_of::<ACCESS_ALLOWED_ACE>() + SECURITY_MAX_SID_SIZE as usize)
            .div_ceil(4)];
    let dacl = acl.as_mut_ptr().cast();
    let mut descriptor = SECURITY_DESCRIPTOR::default();
    let sd = addr_of_mut!(descriptor).cast();
    // FILE_GENERIC_WRITE includes FILE_CREATE_PIPE_INSTANCE for the owner.
    let access = FILE_GENERIC_READ | FILE_GENERIC_WRITE;
    // SAFETY: The SID, DWORD-aligned ACL and descriptor stay live through
    // synchronous instance creation. Windows copies the descriptor.
    unsafe {
        if InitializeAcl(dacl, size_of_val(&acl) as u32, ACL_REVISION) == 0
            || AddAccessAllowedAce(dacl, ACL_REVISION, access, sid) == 0
            || InitializeSecurityDescriptor(sd, SECURITY_DESCRIPTOR_REVISION) == 0
            || SetSecurityDescriptorOwner(sd, sid, 0) == 0
            || SetSecurityDescriptorDacl(sd, 1, dacl, 0) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let mut attrs = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        };
        // Tokio sets FILE_FLAG_OVERLAPPED and defaults to PIPE_UNLIMITED_INSTANCES.
        ServerOptions::new()
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(name, addr_of_mut!(attrs).cast())
    }
}

// A server may be between accepting a connection and creating its successor.
const RETRIES_MS: [u64; 6] = [5, 10, 20, 40, 80, 160];

fn busy(error: &io::Error) -> bool {
    error.raw_os_error() == Some(windows_sys::Win32::Foundation::ERROR_PIPE_BUSY as i32)
}

pub fn connect(name: &str) -> io::Result<File> {
    let name = pipe_name(name)?;
    let mut options = OpenOptions::new();
    options
        .access_mode(FILE_GENERIC_READ | FILE_WRITE_DATA)
        .security_qos_flags(SECURITY_IDENTIFICATION);
    for ms in RETRIES_MS {
        match options.open(&name) {
            Err(e) if busy(&e) => std::thread::sleep(std::time::Duration::from_millis(ms)),
            result => return verified(result?),
        }
    }
    verified(options.open(name)?)
}

#[cfg(feature = "tokio")]
pub async fn connect_async(name: &str) -> io::Result<NamedPipeClient> {
    let name = pipe_name(name)?;
    let mut options = ClientOptions::new();
    options.security_qos_flags(SECURITY_IDENTIFICATION);
    for ms in RETRIES_MS {
        match options.open(&name) {
            Err(e) if busy(&e) => tokio::time::sleep(std::time::Duration::from_millis(ms)).await,
            result => return verified(result?),
        }
    }
    verified(options.open(name)?)
}

fn verified<T: AsRawHandle>(pipe: T) -> io::Result<T> {
    let user = current_user()?;
    let mut owner = null_mut();
    let mut descriptor = null_mut();
    // SAFETY: The owner points inside the returned descriptor. Compare it
    // while live, then release the descriptor exactly once with LocalFree.
    let same_user = unsafe {
        let status = GetSecurityInfo(
            pipe.as_raw_handle(),
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut descriptor,
        );
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let equal = !owner.is_null() && EqualSid(owner, user.header.User.Sid) != 0;
        LocalFree(descriptor);
        equal
    };
    if !same_user {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "IPC owner SID mismatch",
        ));
    }
    Ok(pipe)
}
