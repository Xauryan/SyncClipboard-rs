//! Wizard/settings requests can run before there is any history session.
use qrcodegen_no_heap::{QrCode, QrCodeEcc, Version};
use sc_ipc::asynchronous::tokio::runtime::{Builder, Runtime};
use sc_ipc::serde::{Deserialize, Serialize};
pub use sc_ipc::{
    Capabilities, Config, DeviceInfo, FcmClientConfig, Invitation, InvitationStatus,
    IpcRequest as ControlRequest, IpcResponse as ControlResponse, IssueInvitation, LanService,
    ListenMode, RuntimeStatus, SecretText, SessionState, SpacePolicy, VaultSummary,
};
use std::{io, path::Path};

/// Row-major black (1) and white (0) modules. Render a four-module quiet zone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(crate = "sc_ipc::serde")]
pub struct QrMatrix {
    pub width: u8,
    pub modules: Vec<u8>,
}
impl QrMatrix {
    pub fn encode(text: &str) -> io::Result<Self> {
        let mut temp = [0; Version::MAX.buffer_len()];
        let mut output = [0; Version::MAX.buffer_len()];
        let qr = QrCode::encode_text(
            text,
            &mut temp,
            &mut output,
            QrCodeEcc::Medium,
            Version::MIN,
            Version::MAX,
            None,
            true,
        )
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "QR content too long"))?;
        let width = qr.size() as u8;
        let mut modules = Vec::with_capacity(usize::from(width).pow(2));
        for y in 0..qr.size() {
            for x in 0..qr.size() {
                modules.push(u8::from(qr.get_module(x, y)));
            }
        }
        Ok(Self { width, modules })
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(crate = "sc_ipc::serde")]
pub struct ControlReply {
    pub response: ControlResponse,
    pub qr: Option<QrMatrix>,
}

impl ControlReply {
    pub(crate) fn new(response: ControlResponse) -> io::Result<Self> {
        let qr = match &response {
            ControlResponse::Error(e) => return Err(io::Error::other(e.clone())),
            ControlResponse::Invitation(code) => Some(QrMatrix::encode(&code.uri)?),
            _ => None,
        };
        Ok(Self { response, qr })
    }
}

pub async fn control(root: &Path, req: ControlRequest) -> io::Result<ControlReply> {
    super::session::desktop_control(root, req).await
}

/// Probe the verified IPC endpoint before launching the native resident daemon.
/// The process survives the ephemeral history window. A permission or protocol
/// error must never start a second daemon.
pub fn ensure_daemon() -> io::Result<()> {
    let runtime = Builder::new_current_thread().enable_all().build()?;
    ensure_daemon_at(&sc_ipc::home()?, &runtime)
}

pub(crate) fn ensure_daemon_at(root: &Path, runtime: &Runtime) -> io::Result<()> {
    use std::{
        process::{Command, Stdio},
        time::Duration,
    };
    let probe = || match runtime.block_on(control(root, ControlRequest::Ping)) {
        Ok(ControlReply {
            response: ControlResponse::Ok,
            ..
        }) => Ok(true),
        Ok(_) => Err(io::Error::other("scd Ping failed")),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            Ok(false)
        }
        Err(e) => Err(e),
    };
    if probe()? {
        return Ok(());
    }
    let name = if cfg!(windows) { "scd.exe" } else { "scd" };
    let sibling = std::env::current_exe()?.with_file_name(name);
    let mut command = Command::new(if sibling.try_exists()? {
        &sibling
    } else {
        Path::new(name)
    });
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    command
        .arg("daemon")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    let reaper = launch_in_group(command)?;
    #[cfg(not(unix))]
    let mut child = command.spawn()?;
    for _ in 0..60 {
        if probe()? {
            return Ok(());
        }
        #[cfg(unix)]
        if reaper.is_finished() {
            let status = reaper
                .join()
                .map_err(|_| io::Error::other("sc-reap failed"))??;
            return Err(io::Error::other(format!("scd 已退出 ({status})")));
        }
        #[cfg(not(unix))]
        if let Some(status) = child.try_wait()? {
            return Err(io::Error::other(format!("scd 已退出 ({status})")));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err(io::Error::new(io::ErrorKind::TimedOut, "等待 scd 就绪超时"))
}

#[cfg(unix)]
fn launch_in_group(
    mut command: std::process::Command,
) -> io::Result<std::thread::JoinHandle<io::Result<std::process::ExitStatus>>> {
    use std::os::unix::process::CommandExt;
    command.process_group(0);
    // Spawn inside the waiter so even a thread creation failure cannot
    // leave a child behind. Dropping the JoinHandle detaches the waiter.
    std::thread::Builder::new()
        .name("sc-reap".into())
        .spawn(move || {
            let mut child = command.spawn()?;
            child.wait()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn daemon_has_its_own_process_group_and_is_reaped() -> io::Result<()> {
        let mut command = std::process::Command::new("/bin/sh");
        command.args([
            "-c",
            r#"read pid comm state ppid pgid rest < /proc/self/stat && test "$pgid" = "$pid""#,
        ]);
        let reaper = launch_in_group(command)?;
        assert_eq!(reaper.thread().name(), Some("sc-reap"));
        assert!(reaper.join().expect("waiter panicked")?.success());
        Ok(())
    }

    #[test]
    fn qr_has_valid_size_finders_and_timing() -> io::Result<()> {
        let qr = QrMatrix::encode("HELLO WORLD")?;
        assert_eq!(qr.width, 21);
        assert_eq!(qr.modules.len(), 441);
        assert!(qr.modules.iter().all(|m| *m <= 1));
        for (x, y) in [(0, 0), (14, 0), (0, 14)] {
            for i in 0..7_usize {
                for j in 0..7_usize {
                    let r = i.abs_diff(3).max(j.abs_diff(3));
                    assert_eq!(qr.modules[(i + y) * 21 + j + x], u8::from(r != 2));
                }
            }
        }
        assert_eq!(&qr.modules[134..139], &[1, 0, 1, 0, 1]);
        assert!(QrMatrix::encode(&"a".repeat(5000)).is_err());
        Ok(())
    }
}
