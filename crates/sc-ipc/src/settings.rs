use serde::{Deserialize, Serialize};

/// Redacts sensitive passphrases and recovery codes from Debug formatting.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SecretText(pub String);
impl std::fmt::Debug for SecretText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[REDACTED]")
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ListenMode {
    #[default]
    Loopback,
    Lan,
}

pub const DEFAULT_FILE_SYNC_MAX_BYTES: u64 = 16 * 1024 * 1024;
pub const DEFAULT_DIR_SYNC_MAX_BYTES: u64 = 32 * 1024 * 1024;
pub const DEFAULT_DIR_SYNC_MAX_ENTRIES: u32 = 256;
pub const DEFAULT_DIR_SYNC_MAX_DEPTH: u16 = 8;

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
    /// Explicit opt-in for OS file clipboard auto-upload and auto-materialization.
    pub file_sync_enabled: bool,
    /// Separate opt-in for OS directory clipboard auto-sync.
    pub dir_sync_enabled: bool,
    pub file_sync_max_bytes: u64,
    pub dir_sync_max_bytes: u64,
    pub dir_sync_max_entries: u32,
    pub dir_sync_max_depth: u16,
    /// Optional explicit auto-paste after activating an item from the history panel.
    pub auto_paste_enabled: bool,
    /// Remember LocalVaultKey in OS keystore when available (regular members default true).
    pub e2ee_remember_keystore: bool,
    /// Advertise anonymous `_syncclip._tcp.local.` mDNS when built-in server is in LAN mode.
    pub lan_mdns_enabled: bool,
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
            file_sync_enabled: false,
            dir_sync_enabled: false,
            file_sync_max_bytes: DEFAULT_FILE_SYNC_MAX_BYTES,
            dir_sync_max_bytes: DEFAULT_DIR_SYNC_MAX_BYTES,
            dir_sync_max_entries: DEFAULT_DIR_SYNC_MAX_ENTRIES,
            dir_sync_max_depth: DEFAULT_DIR_SYNC_MAX_DEPTH,
            auto_paste_enabled: false,
            e2ee_remember_keystore: true,
            lan_mdns_enabled: false,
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
        if self.file_sync_max_bytes == 0
            || self.dir_sync_max_bytes == 0
            || self.dir_sync_max_entries == 0
            || !(1..=64).contains(&self.dir_sync_max_depth)
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid file or directory sync limits",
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
#[serde(default)]
pub struct RuntimeStatus {
    pub state: SessionState,
    pub online: bool,
    pub pending: i64,
    pub paused: bool,
    pub clipboard: String,
    pub server_address: Option<String>,
    pub endpoint: Option<String>,
    pub error: Option<String>,
    pub encrypted: bool,
    pub pending_approvals: u32,
    pub web_admin_url: Option<String>,
}
