//! The daemon launches a separate native panel. Cache at most one initial
//! frame, invalidated by either a history change or a new head.
use sc_client::Client;
use sc_model::{HistoryPage, HistoryQuery};
use std::sync::Mutex;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::integrate;

static PREFETCH: Mutex<Option<HistoryPage>> = Mutex::new(None);

pub fn take_page(client: &Client) -> Option<HistoryPage> {
    if client.encrypted() {
        return None;
    }
    let status = client.status.borrow();
    PREFETCH
        .lock()
        .ok()?
        .take()
        .filter(|p| p.revision == status.history_revision && p.head_rev == status.head_rev.0)
}

pub fn show(client: &Client) {
    if client.encrypted() {
        dispatch(HISTORY);
        return;
    }
    let client = client.clone();
    tokio::spawn(async move {
        if let Ok(page) = client
            .query(HistoryQuery {
                limit: 20,
                ..Default::default()
            })
            .await
        {
            *PREFETCH.lock().expect("prefetch") = Some(page);
        }
    });
    tokio::spawn(async {
        if let Err(e) = launch(None).await {
            eprintln!("history panel: {e}");
        }
    });
}

#[cfg(any(target_os = "macos", test))]
fn app_bundle(exe: &std::path::Path) -> anyhow::Result<&std::path::Path> {
    exe.ancestors()
        .nth(3)
        .filter(|bundle| bundle.extension() == Some(std::ffi::OsStr::new("app")))
        .ok_or_else(|| anyhow::anyhow!("scd is outside a macOS app bundle"))
}

#[cfg(test)]
#[test]
fn only_open_app_bundles() {
    use std::path::Path;
    assert_eq!(
        app_bundle(Path::new(
            "/Applications/SyncClipboard.app/Contents/Helpers/scd"
        ))
        .expect("app"),
        Path::new("/Applications/SyncClipboard.app")
    );
    assert!(app_bundle(Path::new("/usr/bin/scd")).is_err());
    assert!(app_bundle(Path::new("/home/user/target/debug/scd")).is_err());
}

async fn launch(page: Option<&str>) -> anyhow::Result<()> {
    use tokio::process::Command;
    let exe = std::env::current_exe()?;
    #[cfg(target_os = "linux")]
    let mut panel = Command::new(exe.with_file_name("sc-ui-linux"));
    #[cfg(windows)]
    let mut panel = Command::new(exe.with_file_name("sc-ui-win.exe"));
    #[cfg(target_os = "macos")]
    let mut panel = {
        let mut open = Command::new("/usr/bin/open");
        open.arg(app_bundle(&exe)?)
            .args(["--args", page.unwrap_or("--history")]);
        open
    };
    #[cfg(not(target_os = "macos"))]
    if let Some(arg) = page {
        panel.arg(arg);
    }
    let mut child = panel.spawn()?;
    child.wait().await?;
    Ok(())
}

pub const HISTORY: i32 = 2;
const UPLOAD: i32 = 3;
const PULL: i32 = 4;
const PAUSE_SHORT: i32 = 5;
const PAUSE_HOUR: i32 = 6;
const PAUSE: i32 = 7;
const RESUME: i32 = 8;
const INVITE: i32 = 9;
const SETTINGS: i32 = 10;
const QUIT: i32 = 11;
const LOCK: i32 = 12;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TrayState {
    pub online: bool,
    pub paired: bool,
    pub paused: bool,
    pub vault: bool,
    pub pending: i64,
}

static TRAY_STATE: std::sync::LazyLock<tokio::sync::watch::Sender<TrayState>> =
    std::sync::LazyLock::new(|| tokio::sync::watch::channel(TrayState::default()).0);

pub fn update(state: TrayState) {
    TRAY_STATE.send_if_modified(|old| {
        if *old == state {
            false
        } else {
            *old = state;
            true
        }
    });
}

#[cfg(any(windows, target_os = "linux"))]
pub(crate) fn menu() -> Vec<(i32, String, bool)> {
    let state = *TRAY_STATE.borrow();
    menu_for(state)
}
#[cfg(any(windows, target_os = "linux"))]
fn menu_for(state: TrayState) -> Vec<(i32, String, bool)> {
    let status = if state.paused {
        "同步已暂停"
    } else if !state.paired {
        "尚未配对"
    } else if state.online {
        "同步在线"
    } else {
        "离线"
    };
    let active = state.paired && !state.paused;
    let mut entries = vec![
        (1, format!("{status} · 待发送 {}", state.pending), false),
        (HISTORY, "打开历史".into(), true),
        (UPLOAD, "立即上传".into(), active),
        (PULL, "立即拉取".into(), active && state.online),
    ];
    if state.paused {
        entries.push((RESUME, "恢复同步".into(), true));
    } else {
        entries.extend([
            (PAUSE_SHORT, "暂停 15 分钟".into(), true),
            (PAUSE_HOUR, "暂停 1 小时".into(), true),
            (PAUSE, "暂停至手动恢复".into(), true),
        ]);
    }
    entries.extend([
        (INVITE, "添加新设备".into(), true),
        (SETTINGS, "设置".into(), true),
    ]);
    if state.vault {
        entries.push((LOCK, "锁定保险库".into(), true));
    }
    entries.push((QUIT, "退出".into(), true));
    entries
}

pub fn dispatch(id: i32) {
    tokio::spawn(async move {
        if let Err(e) = action(id).await {
            eprintln!("tray: {e:#}");
        }
    });
}
async fn action(id: i32) -> anyhow::Result<()> {
    use sc_ipc::IpcRequest as R;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_millis() as i64;
    let req = match id {
        HISTORY => return launch(None).await,
        INVITE => return launch(Some("--add-device")).await,
        SETTINGS => return launch(Some("--settings")).await,
        UPLOAD => R::UploadCurrent,
        PULL => R::PullAndApply,
        PAUSE_SHORT => R::Pause(now + 900_000),
        PAUSE_HOUR => R::Pause(now + 3_600_000),
        PAUSE => R::Pause(i64::MAX),
        RESUME => R::Resume,
        QUIT => R::Stop,
        LOCK => R::LockVault,
        _ => anyhow::bail!("unknown menu item"),
    };
    sc_ipc::asynchronous::request(&sc_ipc::home()?, req).await?;
    Ok(())
}
