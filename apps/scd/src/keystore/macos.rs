use super::*;
use std::{
    ffi::CString,
    ptr::{null, null_mut},
};

unsafe extern "C" {
    fn sc_keychain(account: *const std::ffi::c_char, store: *const u8, load: *mut u8) -> i32;
}

impl Desktop {
    pub fn available() -> bool {
        // SAFETY: Three null arguments select the non-mutating availability probe.
        unsafe { sc_keychain(null(), null(), null_mut()) == 0 }
    }
}
fn check(status: i32) -> Result<()> {
    ensure!(status == 0, "Keychain error {status}");
    Ok(())
}
impl OsKeystore for Desktop {
    fn store(&self, key: &[u8; 32]) -> Result<Vec<u8>> {
        let id = random::<16>()?;
        let account = CString::new(name(&id)?)?;
        // SAFETY: Keychain copies the 32 bytes before this synchronous call returns.
        check(unsafe { sc_keychain(account.as_ptr(), key.as_ptr(), null_mut()) })?;
        Ok(id.to_vec())
    }
    fn load(&self, handle: &[u8]) -> Result<LocalVaultKey> {
        let account = CString::new(name(handle)?)?;
        let mut key = Zeroizing::new([0; 32]);
        // SAFETY: The bridge checks the data length before copying into key.
        check(unsafe { sc_keychain(account.as_ptr(), null(), key.as_mut_ptr()) })?;
        Ok(LocalVaultKey::from_bytes(key))
    }
    fn delete(&self, handle: &[u8]) -> Result<()> {
        let account = CString::new(name(handle)?)?;
        // SAFETY: The account string lives through the synchronous delete.
        check(unsafe { sc_keychain(account.as_ptr(), null(), null_mut()) })
    }
}
