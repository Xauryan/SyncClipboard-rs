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
