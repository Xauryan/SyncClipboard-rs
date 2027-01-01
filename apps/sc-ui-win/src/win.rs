mod controls;
mod render;
mod theme;
use controls::{Click, Controls, SetProcessDpiAwarenessContext};
use sc_ui_core::{
    SelectionSet,
    desktop::{
        Command, Connection, Desktop, Disclosure, Element, FILTERS, Notice, PURGE_WARNING, Page,
        empty, filter, row_text, status,
    },
};

use render::{Hit, Renderer};
use sc_ui_core::{
    Activation, HeightIndex, HistoryKind, ItemId, Rows, UiAction as Action, UiPatch as Patch,
};
use std::cell::RefCell;
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::{Com::*, LibraryLoader::GetModuleHandleW},
        UI::{
            Accessibility::*,
            Controls::{EM_SETCUEBANNER, WM_MOUSELEAVE},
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
    desktop: Desktop,
    controls: Controls,
    confirming: bool,
    checked: SelectionSet,
    rows: Rows,
    render: Renderer,
    selected: usize,
    query_id: u64,
    viewport: Option<(usize, usize)>,
    editing: Option<(ItemId, bool, String)>,
    filter: usize,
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

const PAGES: [Page; 4] = [
    Page::History,
    Page::Onboarding,
    Page::Settings,
    Page::Invite,
];

fn confirm(hwnd: HWND, text: &str) -> bool {
    // SAFETY: The message box copies both strings and remains modal to hwnd.
    unsafe {
        MessageBoxW(
            Some(hwnd),
            &HSTRING::from(text),
            w!("SyncClipboard"),
            MB_OKCANCEL | MB_ICONWARNING | MB_DEFBUTTON2,
        ) == IDOK
    }
}

impl Panel {
    fn send(&mut self, a: Action) {
        if let Some(session) = &self.desktop.session
            && let Err(e) = session.send(a)
        {
            self.desktop.notify(Notice::Error, e.to_string());
            // SAFETY: Invalidate the panel without recursively requesting a new viewport.
            let _ = unsafe { InvalidateRect(Some(self.hwnd), None, false) };
        }
    }

    fn refresh_layout(&mut self, reset: bool) {
        if let Err(e) = self.layout(reset) {
            self.desktop.notify(Notice::Error, e.to_string());
            // SAFETY: Invalidate the panel without recursively requesting a new viewport.
            let _ = unsafe { InvalidateRect(Some(self.hwnd), None, false) };
        }
    }

    fn prompt(&mut self, click: Click) -> Option<&'static str> {
        match click {
            Click::Command(cmd) => {
                self.controls.collect(&mut self.desktop);
                self.desktop.screen.confirmation(cmd)
            }
            Click::Close => {
                self.controls.collect(&mut self.desktop);
                self.desktop.screen.confirmation(Command::Go(Page::History))
            }
            Click::Batch(3) if !self.checked.is_empty() => Some(PURGE_WARNING),
            _ => None,
        }
    }

    fn command(&mut self, click: Click) {
        match click {
            Click::Command(cmd) => {
                if self.desktop.run(cmd) {
                    self.refresh_layout(false);
                }
                self.redraw();
            }
            Click::Close => self.hide(true),
            Click::Grid => {
                self.render.grid = !self.render.grid;
                self.render.scroll = 0;
                self.refresh_layout(false);
            }
            Click::Filter(index) => {
                self.filter = index;
                self.checked.clear();
                self.render.grid = index == 2;
                self.send(Action::SetFilter(filter(index)));
                self.refresh_layout(false);
            }
            Click::Batch(n) => {
                let ids = self.checked.ids();
                let deleted = self.filter != 6;
                if n == 4 {
                    self.checked.clear();
                    self.refresh_layout(false);
                } else if ids.is_empty() {
                    if let Some(row) = self.rows.items.get(self.selected) {
                        match n {
                            0 => self.send(Action::ToggleStar(row.item_id)),
                            1 => self.send(Action::TogglePin(row.item_id)),
                            2 => self.send(if deleted {
                                Action::Delete(row.item_id)
                            } else {
                                Action::Restore(row.item_id)
                            }),
                            _ => self
                                .desktop
                                .notify(Notice::Error, "请先勾选要永久删除的记录"),
                        }
                    }
                } else {
                    match n {
                        0 => self.send(Action::BatchStar(ids, true)),
                        1 => self.send(Action::BatchPin(ids, true)),
                        2 => self.send(Action::BatchDelete(ids, deleted)),
                        3 => self.send(Action::BatchPurge(ids)),
                        _ => (),
                    }
                }
            }
            _ => (),
        }
    }

    fn redraw(&mut self) {
        let range = self.render.visible(self.rows.items.len());
        let (first, end) = (range.start, range.end);
        if self.desktop.screen.page == Page::History && self.viewport != Some((first, end)) {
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
            for ids in ids.chunks(64) {
                self.send(Action::RequestThumbnails(ids.to_vec()));
            }
        }
        if self.desktop.screen.page == Page::History {
            let info = SCROLLINFO {
                cbSize: size_of::<SCROLLINFO>() as u32,
                fMask: SIF_PAGE | SIF_RANGE | SIF_POS | SIF_DISABLENOSCROLL,
                nPage: self.render.viewport() as u32,
                nMax: self.render.heights.total().saturating_sub(1) as i32,
                nPos: self.render.scroll as i32,
                ..Default::default()
            };
            // SAFETY: The scrollbar belongs to this live parent.
            unsafe {
                windows::Win32::UI::Controls::SetScrollInfo(self.hwnd, SB_VERT, &info, true);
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
        let line = index / self.render.columns;
        let start = self.render.heights.prefix(line);
        let end = self.render.heights.prefix(line + 1);
        self.render.scroll = self
            .render
            .scroll
            .max(end.saturating_sub(self.render.viewport()))
            .min(start);
        // SAFETY: UI Automation receives a borrowed provider for the active HWND.
        // The EDIT keeps real keyboard focus, with its own native IME provider.
        unsafe {
            if UiaClientsAreListening().as_bool()
                && let Ok(provider) = UiaHostProviderFromHwnd(self.hwnd)
            {
                let _ = UiaRaiseAutomationEvent(&provider, UIA_AutomationFocusChangedEventId);
            }
        }
        self.redraw();
    }

    fn activate(&mut self, plain_text_only: bool) {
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
        if self.desktop.screen.page != Page::History || self.desktop.session.is_none() {
            // SAFETY: Never keep sensitive forms alive in the hidden TTL cache.
            unsafe {
                PostQuitMessage(0);
            }
            return;
        }
        if let Some((_, _, query)) = self.editing.take() {
            // SAFETY: The native EDIT copies the original query before returning.
            let _ = unsafe { SetWindowTextW(self.edit, &HSTRING::from(query)) };
        }
        self.rows = Rows::default();
        self.checked.clear();
        self.render.alt = false;
        self.render.hover = None;
        self.render.heights = HeightIndex::default();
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
        if let Some(session) = &mut self.desktop.session {
            session.reopen(read_edit(self.edit), filter(self.filter))?;
        }
        Ok(())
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
            VK_UP => self.select(self.selected.saturating_sub(self.render.columns)),
            VK_DOWN => self.select(self.selected + self.render.columns),
            VK_LEFT if self.render.grid => self.select(self.selected.saturating_sub(1)),
            VK_RIGHT if self.render.grid => self.select(self.selected + 1),
            VK_RETURN => self.activate(shift),
            VK_ESCAPE => self.hide(true),
            VK_R if ctrl => self.command(Click::Filter(if self.filter == 6 { 0 } else { 6 })),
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
        // SAFETY: The panel owns this window for the duration of dispatch.
        if unsafe { IsWindowVisible(self.hwnd) }.as_bool() {
            let page = self.desktop.screen.page;
            if page != Page::History {
                self.controls.collect(&mut self.desktop);
            }
            let before = self.controls.mode;
            let old = self.desktop.toast.as_ref().map(|t| t.expires);
            let connection = status(&self.desktop.screen.runtime);
            let busy = self.desktop.busy();
            let changed = self.desktop.tick();
            if changed || before != self.desktop.screen.disclosure() {
                if self.desktop.session.is_none() {
                    self.rows = Rows::default();
                    self.checked.clear();
                    self.render.paths.clear();
                    self.render.discard();
                }
                self.refresh_layout(page != self.desktop.screen.page);
            }
            if busy != self.desktop.busy()
                || connection != status(&self.desktop.screen.runtime)
                || old != self.desktop.toast.as_ref().map(|t| t.expires)
                || self.render.hover.is_some()
                    && self.render.hover_time.elapsed().as_millis() <= 200
            {
                self.redraw();
            }
        }
        while let Some(patch) = self.desktop.session.as_ref().and_then(|s| s.poll()) {
            match patch {
                Patch::ResetSnapshot { .. } | Patch::ApplyPatch { .. } => {
                    let reset = matches!(patch, Patch::ResetSnapshot { .. });
                    let first = if reset { 0 } else { self.rows.items.len() };
                    let selected = self.rows.items.get(self.selected).map(|r| r.item_id);
                    if !self
                        .desktop
                        .session
                        .as_ref()
                        .is_some_and(|s| self.rows.apply(patch, s))
                    {
                        continue;
                    }
                    if reset {
                        self.viewport = None;
                        self.render.hover = None;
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
                    self.desktop.notify(Notice::Error, error);
                    self.redraw();
                }
                Patch::CommandResult(result) => {
                    if let Some(error) = result.error {
                        self.desktop.notify(Notice::Error, error);
                        self.redraw();
                    } else if result.handoff {
                        self.hide(false);
                    } else if result.copied {
                        self.desktop.notify(Notice::Copied, "已复制到剪贴板");
                        self.redraw();
                    } else if result.item_id.is_none() {
                        self.desktop.notify(Notice::Batch, "已完成批量操作");
                        self.checked.clear();
                        self.refresh_layout(false);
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
                Patch::StatusUpdated(s) => {
                    self.desktop.screen.runtime.online = s.online;
                    self.desktop.screen.runtime.pending = s.pending;
                    self.redraw();
                }
                Patch::RosterChanged { pending } => {
                    self.desktop.screen.runtime.pending_approvals = pending
                }
            }
        }
        if self.controls.pending != self.desktop.screen.runtime.pending_approvals {
            self.controls.collect(&mut self.desktop);
            self.refresh_layout(false);
        }
    }

    fn scroll(&mut self, command: SCROLLBAR_COMMAND, delta: i32) {
        let history = self.desktop.screen.page == Page::History;
        let old = if history {
            self.render.scroll as i32
        } else {
            self.controls.offset
        };
        let mut info = SCROLLINFO {
            cbSize: size_of::<SCROLLINFO>() as u32,
            fMask: SIF_ALL,
            ..Default::default()
        };
        // SAFETY: The OS fills the supplied scrollbar info struct.
        if unsafe { GetScrollInfo(self.hwnd, SB_VERT, &mut info) }.is_err() {
            return;
        }
        let next = match command {
            SB_THUMBPOSITION | SB_THUMBTRACK => info.nTrackPos,
            SB_PAGEUP => old - info.nPage as i32,
            SB_PAGEDOWN => old + info.nPage as i32,
            SB_LINEUP => old - delta,
            SB_LINEDOWN => old + delta,
            _ => return,
        };
        if history {
            self.render.hover = None;
            self.render.scroll = next.max(0) as u64;
            self.render.clamp();
            self.redraw();
        } else {
            self.controls.scroll(self.hwnd, next);
        }
    }

    fn message(&mut self, msg: u32, w: WPARAM, l: LPARAM) -> bool {
        // SAFETY: The window procedure dispatches only messages for this live
        // HWND. BeginPaint/EndPaint are paired even when the device is lost.
        unsafe {
            match msg {
                WM_SETFOCUS => {
                    if self.desktop.screen.page == Page::History {
                        let _ = SetFocus(Some(self.edit));
                    }
                }
                WM_COMMAND
                    if l.0 == self.edit.0 as isize
                        && (w.0 >> 16) as u32 == EN_CHANGE
                        && self.editing.is_none() =>
                {
                    if !self.checked.is_empty() {
                        self.checked.clear();
                        self.refresh_layout(false);
                    }
                    self.query_id += 1;
                    self.send(Action::SetQuery {
                        query_id: self.query_id,
                        text: read_edit(self.edit),
                    });
                }
                WM_PAINT => {
                    let mut ps = PAINTSTRUCT::default();
                    let _ = BeginPaint(self.hwnd, &mut ps);
                    self.render.filtered = self.filter != 0 || GetWindowTextLengthW(self.edit) > 0;
                    let result = self.render.paint(
                        self.hwnd,
                        &self.rows,
                        self.selected,
                        &self.checked,
                        &mut self.desktop,
                        self.controls.qr_top - self.controls.offset,
                    );
                    let _ = EndPaint(self.hwnd, &ps);
                    if let Err(error) = result {
                        self.render.discard();
                        if error.code() == D2DERR_RECREATE_TARGET {
                            self.redraw();
                        }
                    }
                }
                WM_SIZE | WM_DPICHANGED => {
                    if msg == WM_DPICHANGED && l.0 != 0 {
                        let r = *(l.0 as *const RECT);
                        let _ = SetWindowPos(
                            self.hwnd,
                            None,
                            r.left,
                            r.top,
                            r.right - r.left,
                            r.bottom - r.top,
                            SWP_NOACTIVATE | SWP_NOZORDER,
                        );
                    }
                    self.controls.collect(&mut self.desktop);
                    self.refresh_layout(false);
                }
                WM_MOUSEWHEEL => self.scroll(SB_LINEUP, (w.0 >> 16) as i16 as i32),
                WM_VSCROLL => self.scroll(SCROLLBAR_COMMAND((w.0 & 0xffff) as i32), 40),
                WM_MOUSEMOVE if self.desktop.screen.page == Page::History => {
                    let hit = self
                        .render
                        .hit(l.0 as i16 as i32, (l.0 >> 16) as i16 as i32)
                        .map(|(i, _)| i)
                        .filter(|i| *i < self.rows.items.len());
                    if self.render.hover != hit {
                        self.render.hover = hit;
                        self.render.hover_time = std::time::Instant::now();
                        let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT {
                            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: self.hwnd,
                            ..Default::default()
                        });
                        self.redraw();
                    }
                }
                WM_MOUSELEAVE | WM_ACTIVATEAPP if msg == WM_MOUSELEAVE || w.0 == 0 => {
                    self.render.hover = None;
                    if msg == WM_ACTIVATEAPP {
                        self.render.alt = false;
                    }
                    self.redraw();
                }
                WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                    let (x, y) = (l.0 as i16 as i32, (l.0 >> 16) as i16 as i32);
                    if y >= self.render.bottom() as i32
                        && x as f32 >= self.render.size.width as f32 - 38. * self.render.scale
                    {
                        self.desktop.toast = None;
                        self.redraw();
                    } else if self.desktop.screen.page == Page::History
                        && let Some((i, hit)) = self.render.hit(x, y)
                        && let Some(row) = self.rows.items.get(i)
                    {
                        if let Hit::Quick(n) = hit {
                            if msg == WM_LBUTTONDOWN {
                                let id = row.item_id;
                                self.send(match n {
                                    0 => Action::Activate {
                                        item_id: id,
                                        plain_text_only: false,
                                    },
                                    1 => Action::ToggleStar(id),
                                    _ if row.deleted => Action::Restore(id),
                                    _ => Action::Delete(id),
                                });
                            }
                        } else if hit == Hit::Check {
                            if msg == WM_LBUTTONDOWN {
                                self.checked.toggle(row.item_id);
                                self.refresh_layout(false);
                            }
                        } else {
                            self.select(i);
                            if msg == WM_LBUTTONDBLCLK {
                                self.activate(false);
                            }
                        }
                    }
                }
                WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED => {
                    self.controls.collect(&mut self.desktop);
                    self.render.colors();
                    self.render.brushes.palette.window(self.hwnd);
                    self.render.brushes.palette.apply(self.edit);
                    self.refresh_layout(false);
                }
                WM_TIMER => self.drain(),
                REOPEN => {
                    self.desktop
                        .open(PAGES.get(w.0).copied().unwrap_or_default());
                    if let Err(error) = self.reopen() {
                        self.desktop.notify(Notice::Error, error.to_string());
                    }
                    let _ = ShowWindow(self.hwnd, SW_RESTORE);
                    let _ = SetForegroundWindow(self.hwnd);
                    if self.desktop.screen.page == Page::History {
                        let _ = SetFocus(Some(self.edit));
                    }
                    self.redraw();
                }
                _ => return false,
            }
        }
        true
    }
}

unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if matches!(msg, WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC | WM_CTLCOLORBTN)
        && let Some(result) = PANEL.with(|slot| {
            let slot = slot.try_borrow().ok()?;
            let panel = slot.as_ref()?;
            let danger = matches!(
                panel.controls.click(l),
                Some(Click::Command(
                    Command::Revoke(_) | Command::Rotate | Command::Cancel
                ))
            );
            Some(
                panel
                    .render
                    .brushes
                    .color(HDC(w.0 as *mut _), msg == WM_CTLCOLOREDIT, danger),
            )
        })
    {
        return result;
    }
    let mut prompt = None;
    let handled = PANEL.with(|slot| {
        let Ok(mut slot) = slot.try_borrow_mut() else {
            // An EDIT or accessibility callback may re-enter. Never let
            // DefWindowProc destroy the window while its owner is borrowed.
            return matches!(msg, WM_CLOSE | REOPEN);
        };
        let Some(panel) = slot.as_mut() else {
            return false;
        };
        // Keep the form, selection and command indices fixed under the dialog.
        if panel.confirming
            && matches!(
                msg,
                WM_TIMER | WM_CLOSE | REOPEN | WM_COMMAND | WM_LBUTTONDOWN | WM_LBUTTONDBLCLK
            )
        {
            return true;
        }
        let click = if msg == WM_CLOSE {
            Some(Click::Close)
        } else if msg == WM_COMMAND && w.0 >> 16 == BN_CLICKED as usize {
            panel.controls.click(l)
        } else {
            None
        };
        if let Some(click) = click {
            if panel.desktop.busy()
                && matches!(click, Click::Command(cmd) if !matches!(cmd, Command::Go(_)))
            {
                panel.desktop.notify(Notice::Info, "正在处理，请稍候…");
                panel.redraw();
            } else if let Some(text) = panel.prompt(click) {
                panel.confirming = true;
                prompt = Some((text, click));
            } else {
                panel.command(click);
            }
            return true;
        }
        panel.message(msg, w, l)
    });
    // MessageBoxW runs a nested message loop. Release the RefCell borrow first.
    if let Some((text, click)) = prompt {
        let approved = confirm(hwnd, text);
        PANEL.with_borrow_mut(|slot| {
            if let Some(panel) = slot {
                panel.confirming = false;
                if approved {
                    panel.command(click);
                }
            }
        });
    }
    if handled {
        return LRESULT(0);
    }
    // SAFETY: Unhandled messages retain their exact system-provided arguments.
    unsafe { DefWindowProcW(hwnd, msg, w, l) }
}

fn create_panel(desktop: Desktop) -> Result<Panel> {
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
        let dpi = controls::GetDpiForSystem().max(96) as i32;
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS,
            w!("SyncClipboard"),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN | WS_VSCROLL,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            680 * dpi / 96,
            760 * dpi / 96,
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
        let render = Renderer::new()?;
        render.brushes.palette.window(hwnd);
        render.brushes.palette.apply(edit);
        Ok(Panel {
            hwnd,
            edit,
            desktop,
            controls: Controls::default(),
            confirming: false,
            checked: SelectionSet::default(),
            render,
            rows: Rows::default(),
            selected: 0,
            query_id: 0,
            viewport: None,
            editing: None,
            filter: 0,
        })
    }
}

pub fn run() -> std::result::Result<(), Box<dyn std::error::Error>> {
    // SAFETY: A single STA owns all HWNDs, COM interfaces and message dispatch.
    // The panel is dropped before CoUninitialize on normal loop termination.
    unsafe {
        SetProcessDpiAwarenessContext(-4); // PER_MONITOR_AWARE_V2
        let page = Page::launch(&std::env::args().nth(1).unwrap_or_default());
        if let Ok(existing) = FindWindowW(CLASS, None) {
            PostMessageW(
                Some(existing),
                REOPEN,
                WPARAM(PAGES.iter().position(|p| *p == page).unwrap_or_default()),
                LPARAM(0),
            )?;
            return Ok(());
        }
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let desktop = match Desktop::new(page) {
            Ok(d) => d,
            Err(e) => {
                MessageBoxW(
                    None,
                    &HSTRING::from(e.to_string()),
                    w!("无法启动 SyncClipboard 后台服务"),
                    MB_ICONERROR,
                );
                return Err(e.into());
            }
        };
        let panel = create_panel(desktop)?;
        let (hwnd, edit) = (panel.hwnd, panel.edit);
        PANEL.set(Some(panel));
        let _ = SendMessageW(hwnd, WM_SIZE, None, None);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetFocus(Some(edit));
        SetTimer(Some(hwnd), 1, 50, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            if matches!(msg.message, WM_SYSKEYDOWN | WM_SYSKEYUP | WM_KEYUP)
                && PANEL.with_borrow_mut(|slot| {
                    let Some(p) = slot else {
                        return false;
                    };
                    if p.desktop.screen.page != Page::History
                        || p.editing.is_some()
                        || p.confirming
                        || composing(edit)
                    {
                        return false;
                    }
                    let key = msg.wParam.0;
                    if key == VK_MENU.0 as usize {
                        let next = msg.message == WM_SYSKEYDOWN;
                        if p.render.alt != next {
                            p.render.alt = next;
                            p.redraw();
                        }
                        return true;
                    }
                    if msg.message == WM_SYSKEYDOWN
                        && (0x31..=0x39).contains(&key)
                        && GetKeyState(VK_MENU.0.into()) < 0
                        && GetKeyState(VK_CONTROL.0.into()) >= 0
                    {
                        if msg.lParam.0 & (1 << 30) == 0
                            && let Some(i) = p.render.shortcuts(p.rows.items.len()).nth(key - 0x31)
                        {
                            p.selected = i;
                            p.activate(false);
                        }
                        return true;
                    }
                    false
                })
            {
                continue;
            }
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
            if msg.message == WM_KEYDOWN
                && msg.wParam.0 == VK_TAB.0 as usize
                && IsDialogMessageW(hwnd, &msg).as_bool()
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
fn hidden_panel_lifecycle() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let desktop = Desktop::connect(
        std::env::temp_dir().join("sc-win-test-no-daemon"),
        Page::History,
    )?;
    // SAFETY: Only the test thread's hidden window, EDIT and COM apartment
    // are touched. No input is sent to an existing desktop window.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let mut panel = create_panel(desktop)?;
        panel.render.size.height = 352;
        panel.render.heights = HeightIndex::new([80; 15]);
        assert_eq!(panel.render.shortcuts(15), 0..4);
        panel.render.scroll = 60;
        assert_eq!(panel.render.shortcuts(15), 1..5);
        panel.render.scroll = 0;
        panel.render.heights = HeightIndex::default();
        panel.desktop.session = Some(sc_ui_core::Session::open(
            std::env::temp_dir().join("sc-win-test-no-daemon"),
            0,
        )?);
        assert!(panel.message(WM_SETFOCUS, WPARAM(0), LPARAM(0)));
        assert_eq!(GetFocus(), panel.edit);
        for tags in [false, true] {
            panel.editing = Some((ItemId([1; 32]), tags, "原搜索词".into()));
            SetWindowTextW(panel.edit, w!("未保存的编辑"))?;
            panel.hide(false);
            assert!(panel.editing.is_none());
            assert_eq!(read_edit(panel.edit), "原搜索词");
        }
        let hwnd = panel.hwnd;
        panel.desktop.screen.page = Page::Settings;
        panel.desktop.screen.config.ui_zoom_percent = 200;
        let title = "Long command caption ".repeat(8);
        panel.desktop.screen.elements = vec![
            Element::Input(sc_ui_core::desktop::Field::MaxBytes, "Limit", "123".into()),
            Element::Button(title.clone(), Command::Save),
        ];
        MoveWindow(hwnd, 0, 0, 340, 280, false)?;
        panel.layout(true)?;
        let button = FindWindowExW(Some(hwnd), None, w!("BUTTON"), &HSTRING::from(title))?;
        let mut rect = RECT::default();
        GetWindowRect(button, &mut rect)?;
        assert!((rect.bottom - rect.top) as f32 > 32.0 * panel.render.scale);
        let search = panel.edit;
        let field = || -> Result<HWND> {
            let first = FindWindowExW(Some(hwnd), None, w!("EDIT"), None)?;
            if first == search {
                FindWindowExW(Some(hwnd), Some(first), w!("EDIT"), None)
            } else {
                Ok(first)
            }
        };
        SetWindowTextW(field()?, w!("456"))?;
        panel.controls.scroll(hwnd, 24);
        assert!(panel.message(WM_SIZE, WPARAM(0), LPARAM(0)));
        assert_eq!(read_edit(field()?), "456");
        assert_eq!(panel.controls.offset, 24);

        panel.confirming = true;
        PANEL.set(Some(panel));
        // Exercise both native re-entry during a mutable borrow and the
        // unborrowed modal loop without requiring a human to dismiss a dialog.
        for event in [WM_CLOSE, REOPEN] {
            PANEL.with_borrow_mut(|_| {
                SendMessageW(hwnd, event, None, None);
            });
            SendMessageW(hwnd, event, None, None);
            assert!(IsWindow(Some(hwnd)).as_bool());
            assert!(!IsWindowVisible(hwnd).as_bool());
        }
        PANEL.set(None);
        DestroyWindow(hwnd)?;
        CoUninitialize();
    }
    Ok(())
}
