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
    let status = client.status.borrow();
    PREFETCH
        .lock()
        .ok()?
        .take()
        .filter(|p| p.revision == status.history_revision && p.head_rev == status.head_rev.0)
}

pub fn show(client: &Client) {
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
        if let Err(e) = launch().await {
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

async fn launch() -> anyhow::Result<()> {
    use tokio::process::Command;
    let exe = std::env::current_exe()?;
    #[cfg(target_os = "linux")]
    let mut panel = Command::new(exe.with_file_name("sc-ui-linux"));
    #[cfg(windows)]
    let mut panel = Command::new(exe.with_file_name("sc-ui-win.exe"));
    #[cfg(target_os = "macos")]
    let mut panel = {
        let mut open = Command::new("/usr/bin/open");
        open.arg(app_bundle(&exe)?).args(["--args", "--history"]);
        open
    };
    let mut child = panel.spawn()?;
    child.wait().await?;
    Ok(())
}
