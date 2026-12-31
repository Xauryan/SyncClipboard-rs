//! Ownership and UTF-8 conversion only. See include/sc_ffi_ui.h.
#![allow(unsafe_code)]

use sc_ipc::serde_json;
use sc_model::ItemId;
use sc_ui_core::{Session, UiAction, UiPatch};
use std::{
    ffi::{CStr, CString, c_char},
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::RecvTimeoutError,
    },
    time::Duration,
};

pub struct ScUi {
    session: Session,
    exited: AtomicBool,
}

fn guard<T: Default>(f: impl FnOnce() -> Option<T>) -> T {
    catch_unwind(AssertUnwindSafe(f))
        .ok()
        .flatten()
        .unwrap_or_default()
}

/// # Safety
/// A non-null home must point to a readable NUL-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sc_ui_create(home: *const c_char, ttl_seconds: u32) -> *mut ScUi {
    guard(|| {
        let root = if home.is_null() {
            sc_ipc::home().ok()?
        } else {
            // SAFETY: The caller keeps this UTF-8 C string valid for this call.
            PathBuf::from(unsafe { CStr::from_ptr(home) }.to_str().ok()?)
        };
        Some(Box::into_raw(Box::new(ScUi {
            session: Session::open(root, ttl_seconds).ok()?,
            exited: AtomicBool::new(false),
        })))
    })
}

/// # Safety
/// ui must remain live and json must be a readable NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sc_ui_send(ui: *const ScUi, json: *const c_char) -> bool {
    guard(|| {
        if json.is_null() {
            return None;
        }
        // SAFETY: No ownership is taken from the caller. Both borrows end here.
        let (ui, json) = unsafe { (ui.as_ref()?, CStr::from_ptr(json)) };
        let action = serde_json::from_slice(json.to_bytes()).ok()?;
        Some(ui.session.send(action).is_ok())
    })
}

/// # Safety
/// ui must remain live. item_id addresses at least 32 readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sc_ui_activate(
    ui: *const ScUi,
    item_id: *const [u8; 32],
    plain_text_only: bool,
) -> bool {
    guard(|| {
        // SAFETY: The caller provides a live session and a 32-byte item ID.
        let (ui, id) = unsafe { (ui.as_ref()?, *item_id.as_ref()?) };
        Some(
            ui.session
                .send(UiAction::Activate {
                    item_id: ItemId(id),
                    plain_text_only,
                })
                .is_ok(),
        )
    })
}

/// # Safety
/// ui must remain live until the call returns, including the wait interval.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sc_ui_poll(ui: *const ScUi, timeout_ms: u32) -> *mut c_char {
    guard(|| {
        // SAFETY: The session is borrowed, and the receiver is serialized internally.
        let ui = unsafe { ui.as_ref() }?;
        let patch = match ui
            .session
            .recv_timeout(Duration::from_millis(timeout_ms.into()))
        {
            Ok(UiPatch::ShouldExit) | Err(RecvTimeoutError::Disconnected) => {
                if ui.exited.swap(true, Ordering::Relaxed) {
                    return None;
                }
                UiPatch::ShouldExit
            }
            Ok(patch) => patch,
            Err(RecvTimeoutError::Timeout) => return None,
        };
        Some(
            CString::new(serde_json::to_vec(&patch).ok()?)
                .ok()?
                .into_raw(),
        )
    })
}

/// # Safety
/// Non-null arguments point to readable NUL-terminated strings for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sc_ui_control(
    home: *const c_char,
    request_json: *const c_char,
) -> *mut c_char {
    let run = || -> std::io::Result<Vec<u8>> {
        if request_json.is_null() {
            return Err(std::io::Error::other("missing request"));
        }
        let root = if home.is_null() {
            sc_ipc::home()?
        } else {
            // SAFETY: The caller keeps the non-null home string alive.
            PathBuf::from(
                unsafe { CStr::from_ptr(home) }
                    .to_str()
                    .map_err(std::io::Error::other)?,
            )
        };
        // SAFETY: The non-null request is borrowed only during decoding.
        let bytes = unsafe { CStr::from_ptr(request_json) }.to_bytes();
        let request = serde_json::from_slice(bytes)?;
        let runtime = sc_ipc::asynchronous::tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let reply = runtime.block_on(sc_ui_core::control(&root, request))?;
        Ok(serde_json::to_vec(&reply)?)
    };
    let result = catch_unwind(AssertUnwindSafe(|| {
        let bytes = run().unwrap_or_else(|error| {
            serde_json::json!({"error": error.to_string()})
                .to_string()
                .into_bytes()
        });
        CString::new(bytes).expect("escaped JSON")
    }))
    .unwrap_or_else(|_| c"{\"error\":\"control failed\"}".to_owned());
    result.into_raw()
}

/// # Safety
/// json must be null or an unmodified, unfreed pointer returned by sc_ui_poll or sc_ui_control.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sc_ui_free(json: *mut c_char) {
    guard(|| {
        if !json.is_null() {
            // SAFETY: This consumes exactly the allocation transferred by into_raw.
            drop(unsafe { CString::from_raw(json) });
        }
        Some(())
    });
}

/// # Safety
/// ui must be null or an exclusively owned, live pointer returned by sc_ui_create.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sc_ui_destroy(ui: *mut ScUi) {
    guard(|| {
        if !ui.is_null() {
            // SAFETY: No receiver or sender is still using this handle.
            drop(unsafe { Box::from_raw(ui) });
        }
        Some(())
    });
}

#[test]
fn disconnected_receiver_synthesizes_exit_once() {
    let ui = ScUi {
        session: Session::open(std::env::temp_dir().join("sc-ffi-test-no-daemon"), 0)
            .expect("session"),
        exited: AtomicBool::new(false),
    };
    ui.session.send(UiAction::WindowHidden).expect("hide");
    // Consume the terminal patch below the ABI, leaving a disconnected
    // receiver with no explicit ShouldExit delivered to the caller.
    while !matches!(
        ui.session
            .recv_timeout(Duration::from_secs(2))
            .expect("patch"),
        UiPatch::ShouldExit
    ) {}
    // SAFETY: The session outlives both polls, and the returned string is freed once.
    unsafe {
        let raw = sc_ui_poll(&ui, 1000);
        assert!(!raw.is_null());
        assert_eq!(CStr::from_ptr(raw), c"\"ShouldExit\"");
        sc_ui_free(raw);
        assert!(sc_ui_poll(&ui, 0).is_null());
    }
}
