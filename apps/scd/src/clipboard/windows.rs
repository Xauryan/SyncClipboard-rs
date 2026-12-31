use super::*;
use sc_core::ContentPolicy;
use std::{
    io,
    ptr::{null, null_mut},
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};
use tokio::sync::oneshot;
use windows_sys::{
    Win32::{
        Foundation::{
            ERROR_CLASS_ALREADY_EXISTS, GetLastError, GlobalFree, HWND, LPARAM, LRESULT, WPARAM,
        },
        System::{
            DataExchange::*,
            LibraryLoader::GetModuleHandleW,
            Memory::*,
            Ole::{CF_DIB, CF_HDROP, CF_UNICODETEXT},
        },
        UI::WindowsAndMessaging::*,
    },
    core::w,
};

const TEXT: u32 = CF_UNICODETEXT as u32;
const WRITE: u32 = WM_APP + 1;

struct CloseOnDrop(usize);

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        // SAFETY: The owner thread processes WM_CLOSE and destroys its own window.
        unsafe {
            PostMessageW(self.0 as HWND, WM_CLOSE, 0, 0);
        }
    }
}

pub(super) async fn run(
    reads: Reads,
    mut writes: Writes,
    state: &watch::Sender<String>,
) -> Result<()> {
    let (init, ready) = oneshot::channel();
    let pending = Arc::new(Mutex::new(None));
    let slot = pending.clone();
    let (done, mut end) = oneshot::channel();
    thread::Builder::new()
        .name("sc-clipboard".into())
        .spawn(move || {
            let _ = done.send(messages(reads, slot, init));
        })?;
    let window = ready.await?;
    state.send_replace("win32".into());
    loop {
        tokio::select! {
            result = &mut end => return result?,
            next = writes.recv() => {
                let Some(write) = next else { break };
                // Only an empty -> occupied transition needs a wake message.
                if pending.lock().expect("clipboard slot").replace(write).is_some() {
                    continue;
                }
                // SAFETY: Only a private wake message is posted. No pointer crosses threads.
                if unsafe { PostMessageW(window.0 as HWND, WRITE, 0, 0) } == 0 {
                    return Err(io::Error::last_os_error().into());
                }
            }
        }
    }
    drop(window);
    end.await?
}

unsafe extern "system" fn clipboard_proc(
    window: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: Called by the system on the window's owner thread. A menu may
    // dispatch WM_CLOSE itself. Leave window and tray teardown to messages().
    unsafe {
        if msg == WM_CLOSE {
            EndMenu();
            PostQuitMessage(0);
            return 0;
        }
        DefWindowProcW(window, msg, wparam, lparam)
    }
}

fn create_window() -> io::Result<HWND> {
    // SAFETY: The module owns this process-local class for its lifetime.
    // Both the callback and the UTF-16 name are static.
    unsafe {
        let instance = GetModuleHandleW(null());
        if instance.is_null() {
            return Err(io::Error::last_os_error());
        }
        let class = WNDCLASSW {
            lpfnWndProc: Some(clipboard_proc),
            hInstance: instance,
            lpszClassName: w!("SyncClip.Clipboard.v1"),
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
            return Err(io::Error::last_os_error());
        }
        let window = CreateWindowExW(
            0,
            class.lpszClassName,
            null(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        if window.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(window)
    }
}

fn messages(
    reads: Reads,
    pending: Arc<Mutex<Option<Write>>>,
    ready: oneshot::Sender<CloseOnDrop>,
) -> Result<()> {
    let window = create_window()?;
    // SAFETY: The clipboard, window and tray icon are owned and destroyed
    // on this dedicated message thread.
    unsafe {
        if AddClipboardFormatListener(window) == 0 {
            let err = io::Error::last_os_error();
            DestroyWindow(window);
            return Err(err.into());
        }
        // Sending the guard also covers cancellation before ready.await finishes.
        let _ = ready.send(CloseOnDrop(window as usize));
        let formats = Formats::register();
        let exclude = RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"));
        let history = RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory"));
        let cloud = RegisterClipboardFormatW(w!("CanUploadToCloudClipboard"));
        FOREGROUND.store(GetForegroundWindow() as usize, Ordering::Relaxed);
        let hook = SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            null_mut(),
            Some(foreground),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        );
        if RegisterHotKey(window, 1, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, VK_V as u32) == 0 {
            eprintln!("Ctrl+Alt+V unavailable: {}", io::Error::last_os_error());
        }
        let mut icon = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: window,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: TRAY,
            hIcon: LoadIconW(null_mut(), IDI_APPLICATION),
            ..Default::default()
        };
        for (slot, c) in icon.szTip.iter_mut().zip("SyncClipboard".encode_utf16()) {
            *slot = c;
        }
        Shell_NotifyIconW(NIM_ADD, &icon);
        let mut sequence = GetClipboardSequenceNumber();
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            match msg.message {
                WM_HOTKEY | TRAY
                    if msg.message == WM_HOTKEY || msg.lParam as u32 == WM_LBUTTONUP =>
                {
                    let target = FOREGROUND.load(Ordering::Relaxed);
                    if !is_panel(target as HWND) {
                        TARGET.store(target, Ordering::Relaxed);
                    }
                    let _ = reads.sender.try_send(Read::Show);
                }
                WRITE | TRAY
                    if msg.message == WRITE
                        || matches!(msg.lParam as u32, WM_RBUTTONUP | WM_CONTEXTMENU) =>
                {
                    if msg.message == TRAY
                        && let Err(e) = popup(window, &reads)
                    {
                        eprintln!("tray: {e}");
                    }
                    // TrackPopupMenuEx may have dispatched the only WRITE wakeup.
                    // Drain the coalesced slot here too. A queued duplicate is harmless.
                    let Some(write) = pending.lock().expect("clipboard slot").take() else {
                        continue;
                    };
                    let sensitive = sc_core::is_invitation(&write.text);
                    let activated = write.activated;
                    let result = windows_write::commit(
                        &write,
                        TEXT,
                        formats.images,
                        |format, bytes, html| {
                            let guard = Clipboard::open(window)?;
                            if !reads.valid(&write)
                                || (write.file.is_some()
                                    && sequence != GetClipboardSequenceNumber())
                            {
                                return Err(io::ErrorKind::Interrupted.into());
                            }
                            if sensitive {
                                if exclude == 0 || history == 0 || cloud == 0 {
                                    return Err(io::Error::last_os_error());
                                }
                                publish(exclude, &1_u32.to_le_bytes(), true)?;
                                publish(history, &0_u32.to_le_bytes(), false)?;
                                publish(cloud, &0_u32.to_le_bytes(), false)?;
                            }
                            publish(format, bytes, !sensitive)?;
                            if !html.is_empty() && formats.html != 0 {
                                publish(formats.html, html, false)?;
                            }
                            if let Some(i) = formats.images.iter().position(|&n| n == format)
                                && formats.aliases[i] != 0
                            {
                                publish(formats.aliases[i], bytes, false)?;
                            }
                            sequence = GetClipboardSequenceNumber();
                            guard.close()
                        },
                        paste,
                    );
                    if let Err(error) = result {
                        eprintln!("clipboard: {error}");
                        if activated {
                            TARGET.store(0, Ordering::Relaxed);
                            icon.uFlags = NIF_INFO;
                            for (slot, c) in icon.szInfo.iter_mut().zip(
                                "自动粘贴未完成，请先核对剪贴板内容。"
                                    .encode_utf16()
                                    .chain([0]),
                            ) {
                                *slot = c;
                            }
                            Shell_NotifyIconW(NIM_MODIFY, &icon);
                        }
                    }
                }
                WM_CLIPBOARDUPDATE => {
                    let current = GetClipboardSequenceNumber();
                    if current == sequence || GetClipboardOwner() == window || !reads.enabled() {
                        sequence = current;
                        continue;
                    }
                    reads.changed();
                    if let Ok(guard) = Clipboard::open(window) {
                        sequence = GetClipboardSequenceNumber();
                        if IsClipboardFormatAvailable(exclude) == 0
                            && let Some(read) = load(&formats)
                        {
                            drop(guard);
                            if matches!(
                                reads.sender.try_send(read),
                                Err(mpsc::error::TrySendError::Closed(_))
                            ) {
                                break;
                            }
                        }
                    }
                }
                _ => {
                    DispatchMessageW(&msg);
                }
            }
        }
        Shell_NotifyIconW(NIM_DELETE, &icon);
        UnregisterHotKey(window, 1);
        if !hook.is_null() {
            UnhookWinEvent(hook);
        }
        RemoveClipboardFormatListener(window);
        DestroyWindow(window);
    }
    Ok(())
}

fn popup(window: HWND, reads: &Reads) -> Result<()> {
    use windows_sys::Win32::Foundation::POINT;
    // SAFETY: The window and menu belong to this thread. AppendMenuW copies
    // each NUL-terminated string. DestroyMenu runs on every return path.
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return Err(io::Error::last_os_error().into());
        }
        let result = (|| -> Result<()> {
            for (id, label, enabled) in crate::desktop::menu() {
                let wide: Vec<u16> = label.encode_utf16().chain([0]).collect();
                if AppendMenuW(
                    menu,
                    if enabled { MF_STRING } else { MF_GRAYED },
                    id as usize,
                    wide.as_ptr(),
                ) == 0
                {
                    return Err(io::Error::last_os_error().into());
                }
            }
            let mut point = POINT::default();
            if GetCursorPos(&mut point) == 0 {
                return Err(io::Error::last_os_error().into());
            }
            // Save the paste target before the hidden popup takes focus.
            let target = FOREGROUND.load(Ordering::Relaxed);
            SetForegroundWindow(window);
            let selected = TrackPopupMenuEx(
                menu,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
                point.x,
                point.y,
                window,
                null(),
            );
            PostMessageW(window, WM_NULL, 0, 0);
            if selected != 0 {
                let action = if selected == crate::desktop::HISTORY {
                    if target != window as usize && !is_panel(target as HWND) {
                        TARGET.store(target, Ordering::Relaxed);
                    }
                    Read::Show
                } else {
                    Read::Menu(selected)
                };
                reads
                    .sender
                    .try_send(action)
                    .map_err(|_| anyhow::anyhow!("tray queue unavailable"))?;
            }
            Ok(())
        })();
        DestroyMenu(menu);
        result
    }
}

pub(super) fn current() -> Result<Read> {
    let _guard = Clipboard::open(null_mut())?;
    // SAFETY: Registered names are static and the clipboard is open on this thread.
    unsafe {
        let exclude = RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"));
        anyhow::ensure!(
            exclude != 0 && IsClipboardFormatAvailable(exclude) == 0,
            "sensitive clipboard"
        );
        load(&Formats::register()).ok_or_else(|| anyhow::anyhow!("unsupported clipboard"))
    }
}

struct Clipboard;
impl Clipboard {
    fn close(self) -> io::Result<()> {
        // SAFETY: This guard owns the calling thread's open clipboard.
        if unsafe { CloseClipboard() } == 0 {
            return Err(io::Error::last_os_error());
        }
        std::mem::forget(self);
        Ok(())
    }

    fn open(window: HWND) -> io::Result<Self> {
        for delay in [0, 5, 10, 20, 40, 80] {
            thread::sleep(Duration::from_millis(delay));
            // SAFETY: This thread owns window. The guard closes each successful open once.
            if unsafe { OpenClipboard(window) } != 0 {
                return Ok(Self);
            }
        }
        Err(io::Error::last_os_error())
    }
}
impl Drop for Clipboard {
    fn drop(&mut self) {
        // SAFETY: This guard was created by a successful OpenClipboard on this thread.
        unsafe {
            CloseClipboard();
        }
    }
}

struct Formats {
    images: [u32; 3],
    aliases: [u32; 3],
    html: u32,
    effect: u32,
}
impl Formats {
    fn register() -> Self {
        // SAFETY: Registered format names are static NUL-terminated UTF-16 strings.
        unsafe {
            Self {
                images: [
                    RegisterClipboardFormatW(w!("PNG")),
                    RegisterClipboardFormatW(w!("GIF")),
                    RegisterClipboardFormatW(w!("WebP")),
                ],
                aliases: [
                    0,
                    RegisterClipboardFormatW(w!("image/gif")),
                    RegisterClipboardFormatW(w!("image/webp")),
                ],
                html: RegisterClipboardFormatW(w!("HTML Format")),
                effect: RegisterClipboardFormatW(w!("Preferred DropEffect")),
            }
        }
    }
}

fn load(formats: &Formats) -> Option<Read> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::UI::Shell::DragQueryFileW;
    // SAFETY: The caller owns the open clipboard until all handles are copied.
    unsafe {
        if IsClipboardFormatAvailable(CF_HDROP as u32) != 0 {
            if formats.effect == 0
                || (IsClipboardFormatAvailable(formats.effect) != 0
                    && !windows_write::is_copy(&binary(formats.effect)?))
            {
                return None;
            }
            let drop = GetClipboardData(CF_HDROP as u32);
            if drop.is_null() || DragQueryFileW(drop, u32::MAX, null_mut(), 0) != 1 {
                return None;
            }
            let len = DragQueryFileW(drop, 0, null_mut(), 0);
            if !(1..=32767).contains(&len) {
                return None;
            }
            let mut buf = vec![0; len as usize + 1];
            if DragQueryFileW(drop, 0, buf.as_mut_ptr(), len + 1) != len {
                return None;
            }
            return Some(Read::File(
                std::ffi::OsString::from_wide(&buf[..len as usize]).into(),
            ));
        }
    }
    for (i, mime) in [(1, Mime::Gif), (2, Mime::Webp), (0, Mime::Png)] {
        for format in [formats.images[i], formats.aliases[i]] {
            if format != 0
                && let Some(bytes) = binary(format)
                && let Some(read) = Read::external(mime, bytes)
            {
                return Some(read);
            }
        }
    }
    if formats.html != 0
        && let Some(html) = binary(formats.html)
        && let Some(text) = load_text()
    {
        return Some(windows_write::rich(text, &html));
    }
    binary(CF_DIB as u32)
        .map(Read::Dib)
        .or_else(|| load_text().map(Read::Text))
}

fn binary(format: u32) -> Option<Vec<u8>> {
    // SAFETY: Clipboard is open on this thread, copy only the bounded locked HGLOBAL.
    unsafe {
        let handle = GetClipboardData(format);
        if handle.is_null() {
            return None;
        }
        let n = GlobalSize(handle);
        if n == 0 || n > IMAGE_LIMIT {
            return None;
        }
        let ptr = GlobalLock(handle).cast::<u8>();
        if ptr.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(ptr, n).to_vec();
        GlobalUnlock(handle);
        Some(bytes)
    }
}

fn load_text() -> Option<String> {
    // SAFETY: The clipboard stays open. GlobalSize bounds the UTF-16 view,
    // which is copied while locked. Windows retains ownership of the handle.
    unsafe {
        let handle = GetClipboardData(TEXT);
        if handle.is_null() {
            return None;
        }
        let count = GlobalSize(handle) / 2;
        let limit = ContentPolicy::default().max_bytes;
        if count == 0 || count > limit + 64 {
            return None;
        }
        let data = GlobalLock(handle).cast::<u16>();
        if data.is_null() {
            return None;
        }
        let units = std::slice::from_raw_parts(data, count);
        let text = units
            .iter()
            .position(|&v| v == 0)
            .and_then(|n| String::from_utf16(&units[..n]).ok())
            .filter(|s| s.len() <= limit);
        GlobalUnlock(handle);
        text
    }
}

fn publish(format: u32, bytes: &[u8], clear: bool) -> io::Result<()> {
    // SAFETY: The fresh movable block fits the byte slice. Ownership
    // passes to Windows only on success. Every failure frees our own block.
    unsafe {
        let handle = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let data = GlobalLock(handle).cast::<u8>();
        if !data.is_null() {
            data.copy_from_nonoverlapping(bytes.as_ptr(), bytes.len());
            GlobalUnlock(handle);
            if (!clear || EmptyClipboard() != 0) && !SetClipboardData(format, handle).is_null() {
                return Ok(());
            }
        }
        let error = io::Error::last_os_error();
        GlobalFree(handle);
        Err(error)
    }
}

use std::sync::atomic::{AtomicUsize, Ordering};
use windows_sys::Win32::UI::{
    Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent},
    Input::KeyboardAndMouse::*,
    Shell::{
        NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
        Shell_NotifyIconW,
    },
};
const TRAY: u32 = WM_APP + 2;
static FOREGROUND: AtomicUsize = AtomicUsize::new(0);
static TARGET: AtomicUsize = AtomicUsize::new(0);
// A second invocation can exit immediately after signalling the original
// panel. Resolve the actual window at the time focus is checked.
fn is_panel(window: HWND) -> bool {
    // SAFETY: FindWindowW uses the same static class as sc-ui-win. Both
    // process IDs are written into local u32s and no HWND is dereferenced.
    unsafe {
        let panel = FindWindowW(w!("SyncClip.History.v1"), null());
        if panel.is_null() || window.is_null() {
            return false;
        }
        let (mut owner, mut current) = (0, 0);
        GetWindowThreadProcessId(panel, &mut owner);
        GetWindowThreadProcessId(window, &mut current);
        owner != 0 && owner == current
    }
}

unsafe extern "system" fn foreground(
    _: HWINEVENTHOOK,
    _: u32,
    window: HWND,
    _: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    FOREGROUND.store(window as usize, Ordering::Relaxed);
}

fn paste() -> io::Result<()> {
    let target = TARGET.swap(0, Ordering::Relaxed) as HWND;
    if target.is_null() {
        return Ok(());
    }
    // SAFETY: No HWND is dereferenced. Verify focus before injecting input,
    // and pass a fixed, initialized INPUT array with the ABI's exact stride.
    unsafe {
        let current = GetForegroundWindow();
        if current != target
            && (!is_panel(current)
                || SetForegroundWindow(target) == 0
                || GetForegroundWindow() != target)
        {
            return Err(io::Error::other("focus changed, use Ctrl+V"));
        }
        let key = |vk, flags| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    dwFlags: flags,
                    ..Default::default()
                },
            },
        };
        let keys = [
            key(VK_CONTROL, 0),
            key(VK_V, 0),
            key(VK_V, KEYEVENTF_KEYUP),
            key(VK_CONTROL, KEYEVENTF_KEYUP),
        ];
        let count = SendInput(4, keys.as_ptr(), std::mem::size_of::<INPUT>() as i32);
        if count != 4 {
            if count > 0 {
                SendInput(2, keys[2..].as_ptr(), std::mem::size_of::<INPUT>() as i32);
            }
            return Err(io::Error::other(
                "automatic paste blocked (possibly UIPI), use Ctrl+V",
            ));
        }
    }
    Ok(())
}

#[test]
fn nested_close_quits_without_destroying_the_owner_window() -> Result<()> {
    let window = create_window()?;
    // SAFETY: Exercise direct WndProc dispatch on a private window and its
    // owner thread. No user clipboard data or input is accessed.
    unsafe {
        SendMessageW(window, WM_CLOSE, 0, 0);
        assert_ne!(IsWindow(window), 0);
        let mut msg = MSG::default();
        assert_ne!(
            PeekMessageW(&mut msg, null_mut(), WM_QUIT, WM_QUIT, PM_REMOVE),
            0
        );
        assert_eq!(msg.message, WM_QUIT);
        assert_ne!(DestroyWindow(window), 0);
    }
    Ok(())
}

#[test]
#[ignore = "opens the tray menu and overwrites the clipboard on an isolated Windows desktop"]
fn modal_menu_drains_writes_and_allows_shutdown() -> Result<()> {
    fn wait_for(mut ready: impl FnMut() -> bool) {
        let start = std::time::Instant::now();
        while !ready() {
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "desktop did not respond"
            );
            thread::yield_now();
        }
    }
    let (sender, _reads) = mpsc::channel(16);
    let (init, ready) = oneshot::channel();
    let pending = Arc::new(Mutex::new(None));
    let slot = pending.clone();
    let owner = thread::spawn(move || {
        messages(
            Reads {
                sender,
                session: None,
            },
            slot,
            init,
        )
    });
    let guard = ready.blocking_recv()?;
    let window = guard.0 as HWND;
    // SAFETY: Post only to our own window and open the clipboard under its
    // normal guard after the hidden window has taken ownership.
    unsafe {
        let tid = GetWindowThreadProcessId(window, null_mut());
        let open_menu = || {
            assert_ne!(PostMessageW(window, TRAY, 0, WM_RBUTTONUP as isize), 0);
            let mut info = GUITHREADINFO {
                cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
                ..Default::default()
            };
            wait_for(|| {
                GetGUIThreadInfo(tid, &mut info) != 0
                    && info.flags & (GUI_INMENUMODE | GUI_POPUPMENUMODE) != 0
            });
        };
        open_menu();
        let text = "syncclip://pair?v=2&tok=test";
        *pending.lock().expect("slot") = Some(Write {
            file: None,
            receipt: 1,
            activated: false,
            text: text.into(),
            image: None,
            html: None,
        });
        // Dispatch the wake directly inside the modal loop, leaving no
        // queued WRITE for GetMessageW when the popup returns.
        SendMessageW(window, WRITE, 0, 0);
        assert_ne!(PostMessageW(window, WM_CANCELMODE, 0, 0), 0);
        wait_for(|| GetClipboardOwner() == window && IsClipboardFormatAvailable(TEXT) != 0);
        assert!(pending.lock().expect("slot").is_none());
        let clipboard = Clipboard::open(null_mut())?;
        assert_eq!(load_text().as_deref(), Some(text));
        for (format, value) in [
            (w!("ExcludeClipboardContentFromMonitorProcessing"), 1_u32),
            (w!("CanIncludeInClipboardHistory"), 0),
            (w!("CanUploadToCloudClipboard"), 0),
        ] {
            let bytes = binary(RegisterClipboardFormatW(format)).expect("exclusion format");
            assert_eq!(&bytes[..4], &value.to_le_bytes());
        }
        clipboard.close()?;
        open_menu();
        drop(guard);
        wait_for(|| owner.is_finished());
        assert_eq!(IsWindow(window), 0);
    }
    owner.join().expect("owner thread")
}
