//! Wizard/settings requests can run before there is any history session.
use qrcodegen_no_heap::{QrCode, QrCodeEcc, Version};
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

#[cfg(test)]
mod tests {
    use super::*;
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
