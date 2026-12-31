use super::*;
use windows::Win32::UI::Controls::SetScrollInfo;

// The locked windows feature set does not include Win32_UI_HiDpi.
#[link(name = "user32")]
unsafe extern "system" {
    pub(super) fn SetProcessDpiAwarenessContext(context: isize) -> i32;
    fn GetDpiForWindow(hwnd: HWND) -> u32;
}

pub fn scale(hwnd: HWND, zoom: u16) -> f32 {
    // SAFETY: Querying the owner thread's live window, no retained pointers.
    unsafe { GetDpiForWindow(hwnd).max(96) as f32 * f32::from(zoom) / 9600.0 }
}

#[derive(Clone, Copy)]
pub enum Click {
    Command(Command),
    Input(usize),
    Check(usize),
    Filter(usize),
    Grid,
    Batch(usize),
    Label,
}

struct Control {
    hwnd: HWND,
    click: Click,
    x: i32,
    y: i32,
}

#[derive(Default)]
pub struct Controls {
    items: Vec<Control>,
    font: HFONT,
    pub offset: i32,
    pub qr_top: i32,
    pub pending: u32,
    height: i32,
    width: i32,
    y: i32,
    line: i32,
}

impl Drop for Controls {
    fn drop(&mut self) {
        // SAFETY: All native children and our font belong to this thread.
        unsafe {
            for c in &self.items {
                let _ = DestroyWindow(c.hwnd);
            }
            if !self.font.is_invalid() {
                let _ = DeleteObject(self.font.into());
            }
        }
    }
}

fn check(hwnd: HWND, value: bool) {
    // SAFETY: This is a live BUTTON owned by this UI thread.
    unsafe {
        SendMessageW(hwnd, BM_SETCHECK, Some(WPARAM(value as usize)), None);
    }
}

impl Controls {
    pub fn click(&self, source: LPARAM) -> Option<Click> {
        self.items
            .iter()
            .find(|c| c.hwnd.0 as isize == source.0)
            .map(|c| c.click)
    }

    pub fn collect(&self, desktop: &mut Desktop) {
        for c in &self.items {
            match c.click {
                Click::Input(i) => {
                    if let Some(Element::Input(_, _, value)) = desktop.screen.elements.get_mut(i) {
                        *value = read_edit(c.hwnd);
                    }
                }
                Click::Check(i) => {
                    if let Some(Element::Check(_, _, value)) = desktop.screen.elements.get_mut(i) {
                        // SAFETY: BM_GETCHECK returns the state of this native checkbox.
                        *value = unsafe { SendMessageW(c.hwnd, BM_GETCHECK, None, None) }.0 == 1;
                    }
                }
                _ => (),
            }
        }
    }

    fn add(
        &mut self,
        parent: HWND,
        text: &str,
        click: Click,
        style: i32,
        column: i32,
        columns: i32,
    ) -> Result<HWND> {
        let width = self.width / columns;
        let input = matches!(click, Click::Input(_));
        let label = matches!(click, Click::Label);
        let class = if input {
            w!("EDIT")
        } else if label {
            w!("STATIC")
        } else {
            w!("BUTTON")
        };
        let mut height = self.line;
        // SAFETY: The parent and font are live for all children. Win32 copies
        // UTF-16 text synchronously. Restore and release the measurement DC.
        unsafe {
            if label
                || style & BS_MULTILINE != 0 && matches!(click, Click::Check(_) | Click::Command(_))
            {
                let dc = GetDC(Some(parent));
                let old = SelectObject(dc, self.font.into());
                let mut r = RECT {
                    right: (width - 32).max(1),
                    ..Default::default()
                };
                let mut wide: Vec<_> = text.encode_utf16().collect();
                DrawTextW(
                    dc,
                    &mut wide,
                    &mut r,
                    DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX,
                );
                let _ = SelectObject(dc, old);
                ReleaseDC(Some(parent), dc);
                height = height.max(r.bottom + 8);
            }
            let mut flags = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style as u32);
            if !label {
                flags |= WS_TABSTOP;
            }
            let hwnd = CreateWindowExW(
                if input {
                    WS_EX_CLIENTEDGE
                } else {
                    WINDOW_EX_STYLE(0)
                },
                class,
                &HSTRING::from(text),
                flags,
                10 + column * width,
                self.y,
                (width - 4).max(1),
                height,
                Some(parent),
                None,
                None,
                None,
            )?;
            SendMessageW(
                hwnd,
                WM_SETFONT,
                Some(WPARAM(self.font.0 as usize)),
                Some(LPARAM(1)),
            );
            self.items.push(Control {
                hwnd,
                click,
                x: 10 + column * width,
                y: self.y,
            });
            if column + 1 == columns {
                self.y += height + 5;
            }
            Ok(hwnd)
        }
    }

    fn note(&mut self, hwnd: HWND, text: &str) -> Result<()> {
        self.add(hwnd, text, Click::Label, 0x80, 0, 1)?; // SS_NOPREFIX
        Ok(())
    }

    pub fn scroll(&mut self, hwnd: HWND, value: i32) {
        self.offset = value.clamp(0, (self.y - self.height).max(0));
        // SAFETY: Positions and scrollbar state apply to live owner-thread HWNDs.
        unsafe {
            let info = SCROLLINFO {
                cbSize: size_of::<SCROLLINFO>() as u32,
                fMask: SIF_PAGE | SIF_RANGE | SIF_POS | SIF_DISABLENOSCROLL,
                nPage: self.height.max(1) as u32,
                nMax: self.y - 1,
                nPos: self.offset,
                ..Default::default()
            };
            SetScrollInfo(hwnd, SB_VERT, &info, true);
            for c in &self.items {
                let _ = SetWindowPos(
                    c.hwnd,
                    None,
                    c.x,
                    c.y - self.offset,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

impl Panel {
    pub(super) fn layout(&mut self, reset: bool) -> Result<()> {
        let scale = scale(self.hwnd, self.desktop.screen.config.ui_zoom_percent);
        self.render.zoom(scale)?;
        let history = self.desktop.screen.page == Page::History;
        let pending = self.desktop.screen.runtime.pending_approvals;
        let hwnd = self.hwnd;
        // SAFETY: Only the live window and its native children are manipulated.
        // The new font replaces the EDIT's old font before old controls drop.
        unsafe {
            let mut rect = RECT::default();
            GetClientRect(hwnd, &mut rect)?;
            let width = (rect.right - 20).max(1);
            // Keep short navigation captions readable on narrow windows at 200%.
            let ui = if history {
                scale.min((width as f32 / 500.0).max(0.75))
            } else {
                scale
            };
            let font = CreateFontW(
                -(15.0 * ui) as i32,
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                0,
                w!("Segoe UI"),
            );
            let mut bar = Controls {
                width,
                height: rect.bottom,
                line: (32.0 * ui).ceil() as i32,
                font,
                y: 8,
                pending,
                items: Vec::new(),
                ..Default::default()
            };
            let _ = ShowWindow(self.edit, if history { SW_SHOW } else { SW_HIDE });
            for (i, (name, page)) in [
                ("历史", Page::History),
                ("添加设备", Page::Invite),
                ("设置", Page::Settings),
            ]
            .into_iter()
            .enumerate()
            {
                bar.add(
                    hwnd,
                    name,
                    Click::Command(Command::Go(page)),
                    0,
                    i as i32,
                    3,
                )?;
            }
            if pending > 0 {
                bar.add(
                    hwnd,
                    &format!("有 {pending} 台新设备等待审批 · 查看"),
                    Click::Command(Command::Go(Page::Vault)),
                    BS_MULTILINE,
                    0,
                    1,
                )?;
            }
            if history {
                MoveWindow(self.edit, 10, bar.y, width - 4, bar.line, true)?;
                bar.y += bar.line + 5;
                for (i, title) in FILTERS.into_iter().enumerate() {
                    let b = bar.add(
                        hwnd,
                        title,
                        Click::Filter(i),
                        BS_CHECKBOX | BS_PUSHLIKE,
                        i as i32,
                        9,
                    )?;
                    check(b, self.filter == i);
                }
                let b = bar.add(hwnd, "网格", Click::Grid, BS_CHECKBOX | BS_PUSHLIKE, 8, 9)?;
                check(b, self.render.grid);
                let trash = self.filter == 6;
                let count = format!("已选 {} · 清空", self.checked.len());
                let labels = [
                    "星标",
                    "置顶",
                    if trash { "恢复" } else { "移入回收站" },
                    "永久删除",
                    &count,
                ];
                let mut col = 0;
                for (i, title) in labels.into_iter().enumerate() {
                    if i == 3 && !trash {
                        continue;
                    }
                    bar.add(
                        hwnd,
                        title,
                        Click::Batch(i),
                        0,
                        col,
                        if trash { 5 } else { 4 },
                    )?;
                    col += 1;
                }
                self.render.top = bar.y as u32;
                let _ = SetFocus(Some(self.edit));
            } else {
                for (i, e) in self.desktop.screen.elements.iter().enumerate() {
                    match e {
                        Element::Note(text) => bar.note(hwnd, text)?,
                        Element::Code(code) => {
                            let per_line = ((width as f32 - 36.0) / (16.0 * ui)).max(1.0) as usize;
                            let mut text = String::new();
                            for (i, ch) in code.0.chars().enumerate() {
                                if i != 0 && i % per_line == 0 {
                                    text.push('\n');
                                }
                                text.push(ch);
                            }
                            bar.note(hwnd, &text)?;
                        }
                        Element::Input(key, title, value) => {
                            bar.note(hwnd, title)?;
                            bar.add(
                                hwnd,
                                value,
                                Click::Input(i),
                                ES_AUTOHSCROLL | if key.secret() { ES_PASSWORD } else { 0 },
                                0,
                                1,
                            )?;
                        }
                        Element::Button(title, cmd) => {
                            bar.add(hwnd, title, Click::Command(*cmd), BS_MULTILINE, 0, 1)?;
                        }
                        Element::Check(_, title, on) => {
                            check(
                                bar.add(
                                    hwnd,
                                    title,
                                    Click::Check(i),
                                    BS_AUTOCHECKBOX | BS_MULTILINE,
                                    0,
                                    1,
                                )?,
                                *on,
                            );
                        }
                        Element::Qr(qr) => {
                            bar.qr_top = bar.y;
                            let n = i32::from(qr.width) + 8;
                            bar.y +=
                                n * (width / n).clamp(1, (4.0 * scale).ceil().max(3.0) as i32) + 8;
                        }
                    }
                }
                bar.scroll(hwnd, if reset { 0 } else { self.controls.offset });
            }
            SendMessageW(
                self.edit,
                WM_SETFONT,
                Some(WPARAM(font.0 as usize)),
                Some(LPARAM(1)),
            );
            self.controls = bar;
            self.render
                .resize(rect.right as u32, rect.bottom as u32, &self.rows);
            self.render.measure(&self.rows, 0);
            self.viewport = None;
        }
        self.redraw();
        Ok(())
    }
}
