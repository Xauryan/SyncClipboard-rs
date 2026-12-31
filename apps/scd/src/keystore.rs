//! Called only from the blocking pool. OS identifiers are fresh for every
//! write and confined to our own namespace, including during retirement.
use anyhow::{Result, ensure};
use sc_core::vault::{LocalVaultKey, envelope::OsKeystore, random};
use zeroize::Zeroizing;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos;
#[cfg(windows)]
#[allow(unsafe_code)]
mod windows;

pub struct Desktop;

fn name(handle: &[u8]) -> Result<String> {
    ensure!(handle.len() == 16, "invalid OS key identifier");
    Ok(format!("SyncClipboard/{}", hex::encode(handle)))
}
