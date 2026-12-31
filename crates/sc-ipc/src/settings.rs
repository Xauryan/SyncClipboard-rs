use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ListenMode {
    #[default]
    Loopback,
    Lan,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Config {
    pub builtin_server: bool,
    pub listen_mode: ListenMode,
    /// Remote service or advertised invitation address. A built-in client uses the bound listener directly.
    pub endpoint: Option<String>,
    pub auto_start: bool,
    pub ui_zoom_percent: u16,
    /// None resumes. i64::MAX means until manually resumed.
    pub pause_until_ms: Option<i64>,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            builtin_server: false,
            listen_mode: ListenMode::Loopback,
            endpoint: None,
            auto_start: false,
            ui_zoom_percent: 100,
            pause_until_ms: None,
        }
    }
}
impl Config {
    pub fn paused(&self, now: i64) -> bool {
        self.pause_until_ms.is_some_and(|end| end > now)
    }
    pub fn validate(&self) -> std::io::Result<()> {
        if !(50..=200).contains(&self.ui_zoom_percent) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "zoom must be 50..=200",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub enum SessionState {
    #[default]
    Unpaired,
    PlainReady,
    VaultLocked,
    VaultPendingApproval,
    VaultReady,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuntimeStatus {
    pub state: SessionState,
    pub online: bool,
    pub pending: i64,
    pub paused: bool,
    pub clipboard: String,
    pub server_address: Option<String>,
    pub endpoint: Option<String>,
    pub error: Option<String>,
}
