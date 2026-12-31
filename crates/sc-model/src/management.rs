//! Data shared by the management API and same-version local IPC.
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Capabilities {
    pub encrypted: bool,
    pub can_manage: bool,
    pub can_purge: bool,
    pub policy: bool,
    pub invitation_version: u8,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct IssueInvitation {
    pub endpoint: String,
    #[serde(default = "default_ttl")]
    pub ttl_secs: u32,
    #[serde(default)]
    pub alt: Vec<String>,
}
fn default_ttl() -> u32 {
    300
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Invitation {
    pub invitation_id: String,
    pub expires_at_ms: i64,
    pub uri: String,
}
impl std::fmt::Debug for Invitation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Invitation")
            .field("invitation_id", &self.invitation_id)
            .field("expires_at_ms", &self.expires_at_ms)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct InvitationStatus {
    pub invitation_id: String,
    pub purpose: String,
    pub issued_by: Option<String>,
    pub created_at_ms: i64,
    pub expires_at_ms: i64,
    pub consumed_at_ms: Option<i64>,
    pub revoked_at_ms: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeviceInfo {
    pub device_id: String,
    pub name: String,
    pub current: bool,
    pub admin: bool,
    pub bridge: bool,
    pub approved: bool,
    pub revoked_at_ms: Option<i64>,
}
