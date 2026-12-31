//! Desktop registration only. Enabling a login entry never launches a second daemon.
use anyhow::Result;

#[cfg(target_os = "linux")]
pub fn set(enabled: bool) -> Result<()> {
    use anyhow::Context;
    use std::{path::PathBuf, process::Command};
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".config")))
        .context("missing HOME")?;
    let service = "syncclipd.service";
    // Prefer the installed package's unit when the user manager can load it.
    let installed = Command::new("systemctl")
        .args(["--user", "cat", service])
        .output()
        .is_ok_and(|o| o.status.success());
    let registered = config
        .join("systemd/user/graphical-session.target.wants")
        .join(service)
        .is_symlink();
    linux(
        &config,
        &std::env::current_exe()?,
        enabled,
        installed || registered,
        |on| {
            let action = if on { "enable" } else { "disable" };
            let out = Command::new("systemctl")
                .args(["--user", action, service])
                .output()?;
            anyhow::ensure!(
                out.status.success(),
                "systemctl {action}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            Ok(())
        },
    )
}

#[cfg(target_os = "linux")]
fn linux(
    config: &std::path::Path,
    exe: &std::path::Path,
    enabled: bool,
    unit: bool,
    systemd: impl FnOnce(bool) -> Result<()>,
) -> Result<()> {
    use anyhow::Context;
    use std::{fs, io::Write};
    let dir = config.join("autostart");
    let path = dir.join("syncclipboard.desktop");
    if unit {
        systemd(enabled)?;
    }
    if !enabled || unit {
        match fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => return Ok(()),
        }
    }
    let name = exe.to_str().context("non-UTF-8 executable")?;
    anyhow::ensure!(
        exe.is_absolute() && !name.contains(['\n', '\r']),
        "invalid executable path"
    );
    // Desktop Entry unescapes general escapes before parsing Exec's quotes.
    let escaped = name
        .replace('%', "%%")
        .replace('\\', r"\\\\")
        .replace('"', r#"\\""#)
        .replace('$', r"\\$")
        .replace('`', r"\\`");
    fs::create_dir_all(&dir)?;
    let mut file = tempfile::NamedTempFile::new_in(&dir)?;
    writeln!(
        file,
        "[Desktop Entry]\nType=Application\nName=SyncClipboard\nExec=\"{escaped}\" daemon\nTerminal=false"
    )?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

#[cfg(windows)]
#[allow(unsafe_code)]
pub fn set(enabled: bool) -> Result<()> {
    use std::{
        os::windows::ffi::OsStrExt,
        ptr::{null, null_mut},
    };
    use windows_sys::{
        Win32::{
            Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
            System::Registry::*,
        },
        core::w,
    };
    let exe = std::env::current_exe()?;
    anyhow::ensure!(exe.is_absolute(), "expected absolute executable path");
    let mut value: Vec<u16> = "\"".encode_utf16().collect();
    value.extend(exe.as_os_str().encode_wide());
    value.extend("\" daemon\0".encode_utf16());
    // SAFETY: Constant UTF-16 key/value names, writable out-handle and a
    // NUL-terminated REG_SZ whose byte length includes the terminator.
    unsafe {
        let mut key = null_mut();
        let err = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run"),
            0,
            null(),
            0,
            KEY_SET_VALUE,
            null(),
            &mut key,
            null_mut(),
        );
        if err != ERROR_SUCCESS {
            return Err(std::io::Error::from_raw_os_error(err as i32).into());
        }
        let result = if enabled {
            RegSetValueExW(
                key,
                w!("SyncClipboard"),
                0,
                REG_SZ,
                value.as_ptr().cast(),
                (value.len() * 2) as u32,
            )
        } else {
            RegDeleteValueW(key, w!("SyncClipboard"))
        };
        RegCloseKey(key);
        if result != ERROR_SUCCESS && (enabled || result != ERROR_FILE_NOT_FOUND) {
            return Err(std::io::Error::from_raw_os_error(result as i32).into());
        }
    }
    Ok(())
}

// The macOS app (v1.1-B) must register itself using SMAppService on the main thread.
#[cfg(target_os = "macos")]
pub fn set(_enabled: bool) -> Result<()> {
    anyhow::bail!("login items are managed by the macOS app")
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn exclusive_login_entries_and_escaped_exec() -> Result<()> {
    let root = tempfile::tempdir()?;
    let exe = std::path::Path::new("/path with space/%user/scd");
    let path = root.path().join("autostart/syncclipboard.desktop");
    linux(root.path(), exe, true, false, |_| panic!("no systemd"))?;
    assert!(
        std::fs::read_to_string(&path)?.contains("Exec=\"/path with space/%%user/scd\" daemon")
    );
    linux(root.path(), exe, true, true, |on| {
        assert!(on);
        Ok(())
    })?;
    assert!(!path.exists());
    linux(root.path(), exe, false, true, |on| {
        assert!(!on);
        Ok(())
    })?;
    linux(root.path(), exe, false, false, |_| panic!())?;
    Ok(())
}
