mod render;

use render::{Renderer, TOP};
use sc_ui_core::{
    Activation, HeightIndex, HistoryFilter, HistoryKind, ItemId, Rows, Session, UiAction as Action,
    UiPatch as Patch, label,
};
use std::cell::RefCell;
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::{Com::*, LibraryLoader::GetModuleHandleW},
        UI::{
            Accessibility::*,
            Controls::EM_SETCUEBANNER,
            Input::{Ime::*, KeyboardAndMouse::*},
            WindowsAndMessaging::*,
        },
    },
    core::{HSTRING, Result, w},
};

const REOPEN: u32 = WM_APP + 1;
const CLASS: windows::core::PCWSTR = w!("SyncClip.History.v1");
thread_local! {static PANEL:RefCell<Option<Panel>>=const {RefCell::new(None)};}

struct Panel {
    hwnd: HWND,
    edit: HWND,
    session: Session,
    rows: Rows,
    render: Renderer,
    selected: usize,
    query_id: u64,
    viewport: Option<(usize, usize)>,
    editing: Option<(ItemId, bool, String)>,
    trash: bool,
}

fn read_edit(edit: HWND) -> String {
    // SAFETY: This thread owns the native EDIT and provides an extra terminator.
    unsafe {
        let mut text = vec![0; GetWindowTextLengthW(edit) as usize + 1];
        let n = GetWindowTextW(edit, &mut text);
        String::from_utf16_lossy(&text[..n as usize])
    }
}

fn composing(edit: HWND) -> bool {
    // SAFETY: The IME context is queried and released against the same HWND.
    unsafe {
        let context = ImmGetContext(edit);
        if context.is_invalid() {
            return false;
        }
        let active = ImmGetCompositionStringW(context, GCS_COMPSTR, None, 0) > 0;
        let _ = ImmReleaseContext(edit, context);
        active
    }
}

impl Panel {
    fn send(&self, a: Action) {
        let _ = self.session.send(a);
    }

    fn redraw(&mut self) {
        let first = self.render.heights.locate(self.render.scroll);
        let end = (self
            .render
            .heights
            .locate(self.render.scroll + self.render.viewport())
            + 1)
        .min(self.rows.items.len());
        if self.viewport != Some((first, end)) {
            self.viewport = Some((first, end));
            self.send(Action::ViewportChanged {
                first_index: first,
                visible_count: end.saturating_sub(first),
            });
            let ids: Vec<_> = self.rows.items[first..end]
                .iter()
                .filter(|r| r.kind == HistoryKind::Image)
                .map(|r| r.item_id)
                .collect();
            if !ids.is_empty() {
                self.send(Action::RequestThumbnails(ids));
            }
        }
        // SAFETY: Request a WM_PAINT for the window owned by this panel.
        let _ = unsafe { InvalidateRect(Some(self.hwnd), None, false) };
    }

    fn select(&mut self, index: usize) {
        let Some(row) = self.rows.items.get(index) else {
            return;
        };
        self.selected = index;
        self.send(Action::Select(row.item_id));
        let start = self.render.heights.prefix(index);
        let end = self.render.heights.prefix(index + 1);
        self.render.scroll = self
            .render
            .scroll
            .max(end.saturating_sub(self.render.viewport()))
            .min(start);
        // SAFETY: UI Automation receives a borrowed provider for the active HWND.
        // The EDIT keeps real keyboard focus, with its own native IME provider.
        unsafe {
            let title = format!(
                "SyncClipboard · {}",
                label(row).lines().next().unwrap_or_default()
            );
            let _ = SetWindowTextW(self.hwnd, &HSTRING::from(title));
            if UiaClientsAreListening().as_bool()
                && let Ok(provider) = UiaHostProviderFromHwnd(self.hwnd)
            {
                let _ = UiaRaiseAutomationEvent(&provider, UIA_AutomationFocusChangedEventId);
            }
        }
        self.redraw();
    }

    fn activate(&self, plain_text_only: bool) {
        if let Some(row) = self.rows.items.get(self.selected) {
            self.send(Action::CloseRequested {
                handoff_paste: Some(Activation {
                    item_id: row.item_id,
                    plain_text_only,
                }),
            });
        }
    }

    fn hide(&mut self, notify: bool) {
        if let Some((_, _, query)) = self.editing.take() {
            // SAFETY: The native EDIT copies the original query before returning.
            let _ = unsafe { SetWindowTextW(self.edit, &HSTRING::from(query)) };
        }
        self.render.discard();
        self.render.paths.clear();
        self.viewport = None;
        // SAFETY: The HWND stays alive for a possible burst reopen.
        let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
        if notify {
            self.send(Action::WindowHidden);
        }
    }

    fn reopen(&mut self) -> std::io::Result<()> {
        self.session.reopen(
            read_edit(self.edit),
            HistoryFilter {
                deleted: self.trash,
                ..Default::default()
            },
        )
    }

    fn key(&mut self, key: VIRTUAL_KEY) -> bool {
        if composing(self.edit) {
            return false;
        }
        // SAFETY: These reads concern the current thread's keyboard queue.
        let (ctrl, shift) = unsafe {
            (
                GetKeyState(VK_CONTROL.0.into()) < 0,
                GetKeyState(VK_SHIFT.0.into()) < 0,
            )
        };
        if self.editing.is_some() {
            if !matches!(key, VK_RETURN | VK_ESCAPE) {
                return false;
            }
            let (item_id, tags, query) = self.editing.take().expect("editing");
            if key == VK_RETURN {
                let text = read_edit(self.edit);
                self.send(if tags {
                    Action::SetTags {
                        item_id,
                        tags: text.split(',').map(str::to_owned).collect(),
                    }
                } else {
                    Action::SetTitle {
                        item_id,
                        title: text,
                    }
                });
            }
            // SAFETY: SetWindowTextW copies the UTF-16 value synchronously.
            let _ = unsafe { SetWindowTextW(self.edit, &HSTRING::from(query)) };
            return true;
        }
        match key {
            VK_UP => self.select(self.selected.saturating_sub(1)),
            VK_DOWN => self.select(self.selected + 1),
            VK_RETURN => self.activate(shift),
            VK_ESCAPE => self.hide(true),
            VK_R if ctrl => {
                self.trash = !self.trash;
                self.send(Action::SetFilter(HistoryFilter {
                    deleted: self.trash,
                    ..Default::default()
                }));
            }
            _ => {
                let Some(row) = self.rows.items.get(self.selected) else {
                    return false;
                };
                match key {
                    VK_S if ctrl => self.send(Action::ToggleStar(row.item_id)),
                    VK_P if ctrl => self.send(Action::TogglePin(row.item_id)),
                    VK_DELETE if ctrl => self.send(if row.deleted {
                        Action::Restore(row.item_id)
                    } else {
                        Action::Delete(row.item_id)
                    }),
                    VK_F2 | VK_T if key == VK_F2 || ctrl => {
                        let tags = key == VK_T;
                        let text = if tags {
                            row.tags.join(", ")
                        } else {
                            row.title.clone().unwrap_or_default()
                        };
                        self.editing = Some((row.item_id, tags, read_edit(self.edit)));
                        // SAFETY: Reuse the same native EDIT for titles and tags.
                        let _ = unsafe { SetWindowTextW(self.edit, &HSTRING::from(text)) };
                    }
                    _ => return false,
                }
            }
        }
        true
    }

    fn drain(&mut self) {
        while let Some(patch) = self.session.poll() {
            match patch {
                Patch::ResetSnapshot { .. } | Patch::ApplyPatch { .. } => {
                    let reset = matches!(patch, Patch::ResetSnapshot { .. });
                    let first = if reset { 0 } else { self.rows.items.len() };
                    let selected = self.rows.items.get(self.selected).map(|r| r.item_id);
                    if !self.rows.apply(patch, &self.session) {
                        continue;
                    }
                    if reset {
                        self.viewport = None;
                        self.selected = self
                            .rows
                            .items
                            .iter()
                            .position(|r| Some(r.item_id) == selected)
                            .unwrap_or(0);
                        self.render.scroll = 0;
                        self.render.paths.clear();
                    }
                    self.render.measure(&self.rows, first);
                    self.redraw();
                }
                Patch::ThumbnailReady {
                    item_id,
                    content_rev,
                    path,
                } => {
                    if self
                        .rows
                        .items
                        .iter()
                        .any(|r| r.item_id == item_id && r.record_rev == content_rev)
                    {
                        self.render.paths.insert(item_id, path);
                        self.redraw();
                    }
                }
                Patch::ThumbnailFailed { error, .. } => {
                    // SAFETY: The window copies the UTF-16 caption synchronously.
                    let _ = unsafe { SetWindowTextW(self.hwnd, &HSTRING::from(error)) };
                }
                Patch::CommandResult(result) => {
                    if let Some(error) = result.error {
                        // SAFETY: Window caption copies the error string before returning.
                        let _ = unsafe { SetWindowTextW(self.hwnd, &HSTRING::from(error)) };
                    } else if result.handoff {
                        self.hide(false);
                    }
                }
                Patch::ShouldExit => {
                    // SAFETY: This panel owns the window. A reopen may have raced
                    // the final timer tick while its WindowShown was in flight.
                    if unsafe { IsWindowVisible(self.hwnd) }.as_bool() && self.reopen().is_ok() {
                        continue;
                    }
                    // SAFETY: End the owning GUI thread's loop after daemon acknowledgement.
                    unsafe {
                        PostQuitMessage(0);
                    }
                    break;
                }
                Patch::StatusUpdated(_) => {}
            }
        }
    }

    fn message(&mut self, msg: u32, w: WPARAM, l: LPARAM) -> bool {
        // SAFETY: The window procedure dispatches only messages for this live
        // HWND. BeginPaint/EndPaint are paired even when the device is lost.
        unsafe {
            match msg {
                WM_SETFOCUS => {
                    let _ = SetFocus(Some(self.edit));
                }
                WM_COMMAND
                    if l.0 == self.edit.0 as isize
                        && (w.0 >> 16) as u32 == EN_CHANGE
                        && self.editing.is_none() =>
                {
                    self.query_id += 1;
                    self.send(Action::SetQuery {
                        query_id: self.query_id,
                        text: read_edit(self.edit),
                    });
                }
                WM_PAINT => {
                    let mut ps = PAINTSTRUCT::default();
                    let _ = BeginPaint(self.hwnd, &mut ps);
                    let result =
                        self.render
                            .paint(self.hwnd, &self.rows, self.selected, &self.session);
                    let _ = EndPaint(self.hwnd, &ps);
                    if let Err(error) = result {
                        self.render.discard();
                        if error.code() == D2DERR_RECREATE_TARGET {
                            self.redraw();
                        }
                    }
                }
                WM_SIZE => {
                    let mut rect = RECT::default();
                    let _ = GetClientRect(self.hwnd, &mut rect);
                    let _ = MoveWindow(self.edit, 12, 10, (rect.right - 24).max(1), 30, true);
                    self.render
                        .resize(rect.right as u32, rect.bottom as u32, &self.rows);
                    self.redraw();
                }
                WM_MOUSEWHEEL => {
                    let delta = (w.0 >> 16) as i16;
                    self.render.scroll =
                        self.render.scroll.saturating_add_signed(-i64::from(delta));
                    self.render.clamp();
                    self.redraw();
                }
                WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                    let y = (l.0 >> 16) as i16;
                    if i32::from(y) >= TOP as i32 {
                        let i = self
                            .render
                            .heights
                            .locate(self.render.scroll + y as u64 - u64::from(TOP));
                        if i < self.rows.items.len() {
                            self.select(i);
                            if msg == WM_LBUTTONDBLCLK {
                                self.activate(false);
                            }
                        }
                    }
                }
                WM_SETTINGCHANGE | WM_SYSCOLORCHANGE => {
                    self.render.colors();
                    self.redraw();
                }
                WM_TIMER => self.drain(),
                WM_CLOSE => self.hide(true),
                REOPEN => {
                    if let Err(error) = self.reopen() {
                        let _ = SetWindowTextW(self.hwnd, &HSTRING::from(error.to_string()));
                    }
                    let _ = ShowWindow(self.hwnd, SW_RESTORE);
                    let _ = SetForegroundWindow(self.hwnd);
                    let _ = SetFocus(Some(self.edit));
                    self.redraw();
                }
                _ => return false,
            }
        }
        true
    }
}

unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // Native EDIT and accessibility calls can synchronously re-enter. Delegate
    // nested messages without manufacturing another mutable panel reference.
    if PANEL.with(|slot| {
        slot.try_borrow_mut()
            .is_ok_and(|mut p| p.as_mut().is_some_and(|p| p.message(msg, w, l)))
    }) {
        return LRESULT(0);
    }
    // SAFETY: Unhandled messages retain their exact system-provided arguments.
    unsafe { DefWindowProcW(hwnd, msg, w, l) }
}

fn create_panel(session: Session) -> Result<Panel> {
    // SAFETY: The caller initialized the current UI apartment. The EDIT is a
    // child of the newly created window and both are confined to this thread.
    unsafe {
        let module = GetModuleHandleW(None)?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            lpszClassName: CLASS,
            hInstance: module.into(),
            style: CS_DBLCLKS,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return Err(windows::core::Error::from_thread());
        }
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            CLASS,
            w!("SyncClipboard"),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            500,
            620,
            None,
            None,
            Some(module.into()),
            None,
        )?;
        let edit = CreateWindowExW(
            WS_EX_CLIENTEDGE,
            w!("EDIT"),
            w!(""),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            12,
            10,
            450,
            30,
            Some(hwnd),
            None,
            Some(module.into()),
            None,
        )?;
        let _ = SendMessageW(
            edit,
            EM_SETCUEBANNER,
            Some(WPARAM(1)),
            Some(LPARAM(w!("搜索剪贴板历史").as_ptr() as isize)),
        );
        Ok(Panel {
            hwnd,
            edit,
            session,
            render: Renderer::new()?,
            rows: Rows::default(),
            selected: 0,
            query_id: 0,
            viewport: None,
            editing: None,
            trash: false,
        })
    }
}

pub fn run() -> std::result::Result<(), Box<dyn std::error::Error>> {
    // SAFETY: A single STA owns all HWNDs, COM interfaces and message dispatch.
    // The panel is dropped before CoUninitialize on normal loop termination.
    unsafe {
        if let Ok(existing) = FindWindowW(CLASS, None) {
            PostMessageW(Some(existing), REOPEN, WPARAM(0), LPARAM(0))?;
            return Ok(());
        }
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let panel = create_panel(Session::local()?)?;
        let (hwnd, edit) = (panel.hwnd, panel.edit);
        PANEL.set(Some(panel));
        let _ = SendMessageW(hwnd, WM_SIZE, None, None);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetFocus(Some(edit));
        SetTimer(Some(hwnd), 1, 50, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            if msg.hwnd == edit
                && msg.message == WM_KEYDOWN
                && PANEL.with(|p| {
                    p.borrow_mut()
                        .as_mut()
                        .is_some_and(|p| p.key(VIRTUAL_KEY(msg.wParam.0 as u16)))
                })
            {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = KillTimer(Some(hwnd), 1);
        PANEL.set(None);
        let _ = DestroyWindow(hwnd);
        CoUninitialize();
    }
    Ok(())
}

#[test]
fn focus_and_cancel_edit_on_hide() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let session = Session::open(std::env::temp_dir().join("sc-win-test-no-daemon"), 0)?;
    // SAFETY: Only the test thread's hidden window, EDIT and COM apartment
    // are touched. No input is sent to an existing desktop window.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let mut panel = create_panel(session)?;
        assert!(panel.message(WM_SETFOCUS, WPARAM(0), LPARAM(0)));
        assert_eq!(GetFocus(), panel.edit);
        for tags in [false, true] {
            panel.editing = Some((ItemId([1; 32]), tags, "原搜索词".into()));
            SetWindowTextW(panel.edit, w!("未保存的编辑"))?;
            panel.hide(false);
            assert!(panel.editing.is_none());
            assert_eq!(read_edit(panel.edit), "原搜索词");
        }
        DestroyWindow(panel.hwnd)?;
        drop(panel);
        CoUninitialize();
    }
    Ok(())
}
