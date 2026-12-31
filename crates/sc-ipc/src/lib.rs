//! Same-version control messages. No network protocol or blob payloads.
mod settings;
pub use sc_model::{
    Capabilities, DeviceInfo, FcmClientConfig, Invitation, InvitationStatus, IssueInvitation,
    LanService, PushRegistration, SpacePolicy, VaultSummary,
};
use sc_model::{HistoryPage, HistoryQuery, ItemId, RecordPatch};
use serde::{Deserialize, Serialize};
pub use settings::*;
use std::io::{self, Read, Write};
use std::path::PathBuf;

#[cfg(feature = "tokio")]
pub mod asynchronous;
#[cfg(unix)]
pub mod unix;
#[cfg(windows)]
#[allow(unsafe_code)]
pub mod windows;

// A maximum-sized text still needs the frame and variant tags and a length.
pub const FRAME_LIMIT: usize = sc_model::SINGLE_BLOB_LIMIT as usize + 4096;

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum IpcRequest {
    Ping,
    GetHead,
    Paste(ItemId),
    Subscribe,
    Pair(String),
    Push(String),
    Pull,
    History,
    Status,
    Stop,
    Wake,
    PushFile(PathBuf),
    PullFile(PathBuf),
    Query(HistoryQuery),
    Patch {
        item_id: ItemId,
        expected_record_rev: i64,
        patch: RecordPatch,
    },
    Activate {
        item_id: ItemId,
        expected_head_rev: Option<u64>,
        plain_text_only: bool,
    },
    Thumbnail(ItemId),
    UiOpened,
    PushDir(PathBuf),
    PullDir(PathBuf),
    PanelPage,
    Runtime,
    GetConfig,
    SetConfig(Config),
    ConfigureBuiltin {
        enabled: bool,
        listen_mode: ListenMode,
        endpoint: Option<String>,
    },
    SetAutoStart(bool),
    SetZoom(u16),
    Capabilities,
    IssueInvitation(IssueInvitation),
    InvitationStatus(String),
    RevokeInvitation(String),
    CopyInvitation(String),
    Devices,
    RevokeDevice(String),
    GetPolicy,
    SetPolicy(SpacePolicy),
    Pause(i64),
    Resume,
    PullAndApply,
    UploadCurrent,
    PurgeItems(Vec<ItemId>),
    BatchPatch {
        item_ids: Vec<ItemId>,
        patch: RecordPatch,
    },
    DiscoverLan,
    OpenWebAdmin,
    LockVault,
    VaultInfo,
    VaultCreate {
        uri: Option<SecretText>,
        listen_mode: ListenMode,
        endpoint: Option<String>,
        passphrase: Option<SecretText>,
        remember_keystore: bool,
    },
    VaultJoin {
        uri: SecretText,
        admin_signing_hex: Option<String>,
        passphrase: Option<SecretText>,
        remember_keystore: bool,
    },
    VaultUnlock {
        passphrase: Option<SecretText>,
        remember_keystore: bool,
    },
    VaultApprove(String),
    VaultRotate,
    VaultRecoveryCode,
    VaultRecover {
        code: SecretText,
        passphrase: Option<SecretText>,
        remember_keystore: bool,
    },
    VaultChangePassphrase {
        current: Option<SecretText>,
        next: SecretText,
    },
    VaultSetKeystore {
        enabled: bool,
        passphrase: Option<SecretText>,
    },
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum IpcResponse {
    Ok,
    Head(Option<ItemId>),
    Error(String),
    Text(String),
    WorkerDone {
        retire: bool,
    },
    Page(HistoryPage),
    Reopened(bool),
    Thumbnail {
        item_id: ItemId,
        path: PathBuf,
        cached: bool,
    },
    Runtime(RuntimeStatus),
    Config(Config),
    Capabilities(Capabilities),
    Invitation(Invitation),
    InvitationStatus(InvitationStatus),
    Devices(Vec<DeviceInfo>),
    Policy(SpacePolicy),
    LanServices(Vec<LanService>),
    Vault(VaultSummary),
    RecoveryCode(SecretText),
    WebAdminUrl(String),
    BatchUpdated(u32),
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, Clone)]
pub enum IpcEvent {
    HeadChanged(Option<ItemId>),
    HistoryChanged,
    Revision {
        revision: i64,
        head_rev: u64,
        online: bool,
        pending: i64,
    },
    RosterChanged {
        pending: u32,
    },
}

/// Explicitly tag asynchronous notifications on the same byte stream as replies.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum IpcFrame {
    Request(IpcRequest),
    Response(IpcResponse),
    Event(IpcEvent),
    Work(WorkerJob),
}

fn invalid(reason: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

fn checked_len(len: usize) -> io::Result<usize> {
    if len == 0 || len > FRAME_LIMIT {
        return Err(invalid("invalid IPC frame length"));
    }
    Ok(len)
}

/// Encode a complete frame including the little-endian length prefix.
pub fn encode_frame(frame: &IpcFrame) -> io::Result<Vec<u8>> {
    let len = checked_len(postcard::experimental::serialized_size(frame).map_err(invalid)?)?;
    let mut bytes = vec![0; len + 4];
    bytes[..4].copy_from_slice(&(len as u32).to_le_bytes());
    postcard::to_slice(frame, &mut bytes[4..]).map_err(invalid)?;
    Ok(bytes)
}

/// Decode exactly one length-prefixed frame.
pub fn decode_frame(bytes: &[u8]) -> io::Result<IpcFrame> {
    let (prefix, body) = bytes
        .split_first_chunk::<4>()
        .ok_or_else(|| invalid("missing IPC length"))?;
    if checked_len(u32::from_le_bytes(*prefix) as usize)? != body.len() {
        return Err(invalid("IPC length mismatch"));
    }
    decode_body(body)
}

fn decode_body(body: &[u8]) -> io::Result<IpcFrame> {
    let (frame, remaining) = postcard::take_from_bytes(body).map_err(invalid)?;
    if !remaining.is_empty() {
        return Err(invalid("trailing IPC data"));
    }
    Ok(frame)
}

pub fn write_frame(stream: &mut impl Write, frame: &IpcFrame) -> io::Result<()> {
    stream.write_all(&encode_frame(frame)?)
}

pub fn read_frame(stream: &mut impl Read) -> io::Result<IpcFrame> {
    let mut prefix = [0; 4];
    stream.read_exact(&mut prefix)?;
    let mut body = vec![0; checked_len(u32::from_le_bytes(prefix) as usize)?];
    stream.read_exact(&mut body)?;
    decode_body(&body)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImageSource {
    Rgba {
        width: u32,
        height: u32,
    },
    Bmp,
    Dib,
    Png,
    Jpeg,
    #[cfg(target_os = "macos")]
    Tiff,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Task {
    TranscodeImage(ImageSource),
    GenerateThumbnail(ImageSource),
    SanitizeHtml,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerJob {
    pub task: Task,
    pub input: PathBuf,
    pub output: PathBuf,
}

#[cfg(feature = "ui-json")]
pub use {serde, serde_json};

pub fn home() -> io::Result<PathBuf> {
    if let Some(path) = std::env::var_os("SC_HOME") {
        return Ok(path.into());
    }
    let key = if cfg!(windows) {
        "LOCALAPPDATA"
    } else {
        "HOME"
    };
    Ok(
        PathBuf::from(std::env::var_os(key).ok_or_else(|| invalid("set SC_HOME"))?)
            .join(".syncclip"),
    )
}

#[cfg(unix)]
pub fn endpoint(root: &std::path::Path) -> PathBuf {
    root.join("ipc")
}
#[cfg(windows)]
pub fn endpoint(root: &std::path::Path) -> String {
    blake3::hash(root.as_os_str().as_encoded_bytes())
        .to_hex()
        .to_string()
}
