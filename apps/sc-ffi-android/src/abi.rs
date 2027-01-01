#![allow(unsafe_code)]
use super::*;
use std::{
    ffi::{CStr, CString, c_char},
    os::fd::{FromRawFd, OwnedFd},
};

fn string(s: *const c_char) -> Result<String> {
    ensure!(!s.is_null(), "null string");
    // SAFETY: The C caller lends a readable NUL-terminated string for the call.
    Ok(unsafe { CStr::from_ptr(s) }.to_str()?.to_owned())
}

pub(super) fn take_file(fd: i32) -> Result<File> {
    ensure!(fd >= 0, "invalid fd");
    // SAFETY: Both ABIs transfer one valid, uniquely owned descriptor at entry.
    Ok(File::from(unsafe { OwnedFd::from_raw_fd(fd) }))
}

fn output(s: String) -> Result<*mut c_char> {
    Ok(CString::new(s)?.into_raw())
}

macro_rules! status{
    ($name:ident($($arg:ident: $ty:ty),*) $call:expr)=>{
        #[unsafe(no_mangle)]
        pub extern "C" fn $name($($arg:$ty),*)->bool{
            guarded(||{ $call?;Ok(true) })
        }
    }
}

status!(sc_android_init(home:*const c_char,invitation:*const c_char) init(string(home)?,string(invitation)?));
status!(sc_android_start() start());
status!(sc_android_stop() stop());
status!(sc_android_on_network_changed(on:bool) command(Command::Network(on)));
status!(sc_android_on_screen_state_changed(on:bool) command(Command::Screen(on)));
status!(sc_android_submit_text(text:*const c_char) submit_text(string(text)?));
status!(sc_android_await_pending() await_pending());
status!(sc_android_submit_fd(fd:i32,mime:*const c_char,name:*const c_char) submit_fd(take_file(fd)?,string(mime)?,string(name)?));
status!(sc_android_export_blob_to_path(id:*const c_char,path:*const c_char) export_blob_to_path(string(id)?,string(path)?));
status!(sc_android_ui_send_action(json:*const c_char) ui_send_action(string(json)?));

#[unsafe(no_mangle)]
pub extern "C" fn sc_android_ui_poll_patch(ms: u32) -> *mut c_char {
    guarded(|| output(ui_poll_patch(ms)?))
}
#[unsafe(no_mangle)]
pub extern "C" fn sc_android_pull_text() -> *mut c_char {
    guarded(|| output(pull_text()?))
}
#[unsafe(no_mangle)]
pub extern "C" fn sc_android_wait_text() -> *mut c_char {
    guarded(|| output(wait_text()?))
}
#[unsafe(no_mangle)]
pub extern "C" fn sc_android_free(ptr: *mut c_char) {
    guarded(|| {
        if !ptr.is_null() {
            // SAFETY: Caller returns exactly one unmodified allocation from output().
            drop(unsafe { CString::from_raw(ptr) });
        }
        Ok(())
    })
}

status!(sc_android_notify_clipboard_changed() notify_clipboard_changed());
status!(sc_android_on_environment_changed(net:bool,metered:bool,screen:bool,saver:bool)
    sync::environment(sync::EnvState{net_available:net,metered,screen_on:screen,battery_saver:saver}));
status!(sc_android_submit_clipboard_fd(fd:i32,mime:*const c_char,name:*const c_char)
    submit_provider(take_file(fd)?,string(mime)?,string(name)?,sc_core::CaptureOrigin::Clipboard));
status!(sc_android_submit_screenshot_fd(fd:i32,mime:*const c_char,name:*const c_char)
    submit_provider(take_file(fd)?,string(mime)?,string(name)?,sc_core::CaptureOrigin::Screenshot));
status!(sc_android_submit_otp(code:*const c_char) submit_otp(string(code)?));
status!(sc_android_export_blob_to_fd(id:*const c_char,fd:i32) media::export_blob_to_fd(take_file(fd)?,&string(id)?));
status!(sc_android_cancel_media_fetch(id:i64) fetch::cancel(id));
status!(sc_android_sync_once(ms:i32) sync::once(ms,None));

#[unsafe(no_mangle)]
pub extern "C" fn sc_android_status() -> *mut c_char {
    guarded(|| output(ui::status()?))
}
#[unsafe(no_mangle)]
pub extern "C" fn sc_android_control(json: *const c_char) -> *mut c_char {
    guarded(|| output(ui::control(&string(json)?)?))
}
#[unsafe(no_mangle)]
pub extern "C" fn sc_android_wait_remote_write() -> *mut c_char {
    guarded(|| output(wait_remote_write()?))
}
#[unsafe(no_mangle)]
pub extern "C" fn sc_android_wait_revision(after: i64, ms: i32) -> i64 {
    guarded(|| wait_revision(after, ms).map(Some)).unwrap_or(-1)
}
#[unsafe(no_mangle)]
pub extern "C" fn sc_android_start_media_fetch(item: *const c_char) -> i64 {
    guarded(|| fetch::start(&string(item)?))
}
#[unsafe(no_mangle)]
pub extern "C" fn sc_android_wait_media_fetch(id: i64, ms: i32) -> *mut c_char {
    guarded(|| output(fetch::wait(id, ms)?))
}
