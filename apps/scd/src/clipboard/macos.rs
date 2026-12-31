use super::*;
use std::sync::OnceLock;

static READS: OnceLock<Reads> = OnceLock::new();
unsafe extern "C" {
    fn sc_mac_install(callback: extern "C" fn(i32, *const u8, usize) -> bool);
    fn sc_mac_loop();
    fn sc_mac_write(
        kind: i32,
        bytes: *const u8,
        len: usize,
        html: *const u8,
        html_len: usize,
        write: *const std::ffi::c_void,
    );
}

pub fn main_loop() {
    // SAFETY: Called once on the process main thread for a native daemon.
    unsafe {
        sc_mac_loop();
    }
}

extern "C" fn receive(kind: i32, data: *const u8, len: usize) -> bool {
    let Some(reads) = READS.get() else {
        return false;
    };
    let read = match kind {
        8 => {
            reads.changed();
            return reads.enabled();
        }
        10 if !data.is_null() => {
            // SAFETY: sc_mac_write synchronously passes back the borrowed Write.
            return reads.valid(unsafe { &*data.cast::<Write>() });
        }
        7 => Read::Wake,
        _ if !data.is_null() && len <= IMAGE_LIMIT => {
            // SAFETY: The synchronous callback borrows a live NSData. Copy before returning.
            let bytes = unsafe { std::slice::from_raw_parts(data, len) }.to_vec();
            if kind == 9 {
                use std::os::unix::ffi::OsStringExt;
                Read::File(std::ffi::OsString::from_vec(bytes).into())
            } else if kind == 4 {
                Read::Tiff(bytes)
            } else {
                let mime = match kind {
                    0 => Mime::Png,
                    1 => Mime::Jpeg,
                    2 => Mime::Gif,
                    3 => Mime::Webp,
                    5 => Mime::Text,
                    _ => return true,
                };
                let Some(read) = Read::external(mime, bytes) else {
                    return true;
                };
                read
            }
        }
        _ => return true,
    };
    reads.sender.try_send(read).is_ok()
}

pub(super) async fn run(
    reads: Reads,
    mut writes: Writes,
    state: &watch::Sender<String>,
) -> Result<()> {
    anyhow::ensure!(
        READS.set(reads).is_ok(),
        "macOS clipboard already registered"
    );
    // SAFETY: The function pointer remains valid for the process lifetime.
    unsafe {
        sc_mac_install(receive);
    }
    state.send_replace("macos".into());
    while let Some(write) = writes.recv().await {
        use std::os::unix::ffi::OsStrExt;
        let (kind, bytes) = match &write.image {
            None if write.file.is_some() => (
                9,
                write
                    .file
                    .as_ref()
                    .expect("file")
                    .path
                    .as_os_str()
                    .as_bytes(),
            ),
            None => (
                if sc_core::is_invitation(&write.text) {
                    6
                } else {
                    5
                },
                write.text.as_bytes(),
            ),
            Some(image) => (
                match image.mime {
                    Mime::Png => 0,
                    Mime::Jpeg => 1,
                    Mime::Gif => 2,
                    Mime::Webp => 3,
                    _ => continue,
                },
                image.bytes.as_ref(),
            ),
        };
        let html = write.html.as_deref().unwrap_or_default().as_bytes();
        // SAFETY: Both slices remain valid until the callee has copied them.
        unsafe {
            sc_mac_write(
                kind,
                bytes.as_ptr(),
                bytes.len(),
                html.as_ptr(),
                html.len(),
                std::ptr::from_ref(&write).cast(),
            );
        }
    }
    Ok(())
}
