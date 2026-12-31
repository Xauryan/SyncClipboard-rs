use super::*;
use std::{
    io,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::{Credentials::*, Cryptography::*},
};
use zeroize::Zeroize;

fn target(handle: &[u8]) -> Result<Vec<u16>> {
    Ok(name(handle)?.encode_utf16().chain([0]).collect())
}

impl Desktop {
    pub fn available() -> bool {
        let mut types = [0; CRED_TYPE_MAXIMUM as usize];
        // SAFETY: types contains one slot for every credential type.
        unsafe {
            CredGetSessionTypes(types.len() as u32, types.as_mut_ptr()) != 0
                && types[CRED_TYPE_GENERIC as usize] >= CRED_PERSIST_LOCAL_MACHINE
        }
    }
}
impl OsKeystore for Desktop {
    fn store(&self, key: &[u8; 32]) -> Result<Vec<u8>> {
        let id = random::<16>()?;
        let mut name = target(&id)?;
        let input = CRYPT_INTEGER_BLOB {
            cbData: 32,
            pbData: key.as_ptr().cast_mut(),
        };
        let mut sealed = CRYPT_INTEGER_BLOB::default();
        // SAFETY: DPAPI reads the 32 live bytes, returning a LocalAlloc buffer.
        // CredWriteW copies the blob before LocalFree. No machine-wide DPAPI flag.
        unsafe {
            if CryptProtectData(
                &input,
                null(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut sealed,
            ) == 0
            {
                return Err(io::Error::last_os_error().into());
            }
            let cred = CREDENTIALW {
                Type: CRED_TYPE_GENERIC,
                TargetName: name.as_mut_ptr(),
                CredentialBlobSize: sealed.cbData,
                CredentialBlob: sealed.pbData,
                Persist: CRED_PERSIST_LOCAL_MACHINE,
                ..Default::default()
            };
            let ok = CredWriteW(&cred, 0);
            let err = io::Error::last_os_error();
            LocalFree(sealed.pbData.cast());
            if ok == 0 {
                return Err(err.into());
            }
        }
        Ok(id.to_vec())
    }

    fn load(&self, handle: &[u8]) -> Result<LocalVaultKey> {
        let name = target(handle)?;
        let mut cred = null_mut();
        let mut raw = CRYPT_INTEGER_BLOB::default();
        // SAFETY: CredReadW owns the input blob until CredFree. The successful
        // DPAPI output is live and writable until we erase and free it here.
        unsafe {
            if CredReadW(name.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred) == 0 {
                return Err(io::Error::last_os_error().into());
            }
            let input = CRYPT_INTEGER_BLOB {
                cbData: (*cred).CredentialBlobSize,
                pbData: (*cred).CredentialBlob,
            };
            let ok = CryptUnprotectData(
                &input,
                null_mut(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut raw,
            );
            let err = io::Error::last_os_error();
            CredFree(cred.cast());
            if ok == 0 {
                return Err(err.into());
            }
            ensure!(!raw.pbData.is_null(), "missing DPAPI key");
            let bytes = std::slice::from_raw_parts_mut(raw.pbData, raw.cbData as usize);
            let result = <[u8; 32]>::try_from(&*bytes).map(Zeroizing::new);
            bytes.zeroize();
            LocalFree(raw.pbData.cast());
            Ok(LocalVaultKey::from_bytes(result?))
        }
    }

    fn delete(&self, handle: &[u8]) -> Result<()> {
        let name = target(handle)?;
        // SAFETY: name is a live, NUL-terminated target in our namespace.
        if unsafe { CredDeleteW(name.as_ptr(), CRED_TYPE_GENERIC, 0) } == 0 {
            return Err(io::Error::last_os_error().into());
        }
        Ok(())
    }
}
