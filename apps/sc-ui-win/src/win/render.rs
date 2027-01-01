use super::*;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use windows::Win32::Graphics::{
    Direct2D::{Common::*, *},
    DirectWrite::*,
    Imaging::*,
};

pub struct Renderer {
    factory: ID2D1Factory,
    write: IDWriteFactory,
    fonts: Fonts,
    wic: IWICImagingFactory,
    target: Option<ID2D1HwndRenderTarget>,
    bitmaps: HashMap<ItemId, ID2D1Bitmap>,
    pub paths: HashMap<ItemId, PathBuf>,
    pub size: D2D_SIZE_U,
    pub top: u32,
    pub scale: f32,
    pub grid: bool,
    pub columns: usize,
    pub heights: HeightIndex,
    pub scroll: u64,
    pub brushes: theme::Brushes,
    pub hover: Option<usize>,
    pub hover_time: std::time::Instant,
    pub alt: bool,
    pub filtered: bool,
}

#[derive(PartialEq, Eq)]
pub enum Hit {
    Row,
    Check,
    Quick(usize),
}

struct Fonts {
    title: IDWriteTextFormat,
    body: IDWriteTextFormat,
    meta: IDWriteTextFormat,
    icons: IDWriteTextFormat,
}

impl Fonts {
    fn new(write: &IDWriteFactory, s: f32) -> Result<Self> {
        // SAFETY: The system font collection and formats stay on this apartment.
        unsafe {
            let mut fonts = None;
            write.GetSystemFontCollection(&mut fonts, false)?;
            let variable = w!("Segoe UI Variable Text");
            let mut exists = windows::core::BOOL::default();
            if let Some(collection) = fonts {
                collection.FindFamilyName(variable, &mut 0, &mut exists)?;
            }
            let family = if exists.as_bool() {
                variable
            } else {
                w!("Segoe UI")
            };
            let make = |face, weight, size: f32| -> Result<IDWriteTextFormat> {
                let font = write.CreateTextFormat(
                    face,
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size * s,
                    w!(""),
                )?;
                if size != 13.5 {
                    font.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                }
                Ok(font)
            };
            Ok(Self {
                title: make(family, DWRITE_FONT_WEIGHT_SEMI_BOLD, 14.5)?,
                body: make(family, DWRITE_FONT_WEIGHT_NORMAL, 13.5)?,
                meta: make(family, DWRITE_FONT_WEIGHT_NORMAL, 11.5)?,
                icons: make(w!("Segoe MDL2 Assets"), DWRITE_FONT_WEIGHT_NORMAL, 16.)?,
            })
        }
    }
}

fn color(rgb: u32) -> D2D1_COLOR_F {
    let channel = |shift: u32| ((rgb >> shift) & 255) as f32 / 255.;
    D2D1_COLOR_F {
        r: channel(16),
        g: channel(8),
        b: channel(0),
        a: 1.,
    }
}

struct Canvas<'a> {
    target: &'a ID2D1HwndRenderTarget,
    ink: ID2D1SolidColorBrush,
}

impl Canvas<'_> {
    fn round(&self, r: D2D_RECT_F, radius: f32, fill: u32, stroke: Option<u32>) {
        if r.right <= r.left || r.bottom <= r.top {
            return;
        }
        let shape = D2D1_ROUNDED_RECT {
            rect: r,
            radiusX: radius,
            radiusY: radius,
        };
        // SAFETY: The target and brush are live throughout BeginDraw/EndDraw.
        unsafe {
            self.ink.SetColor(&color(fill));
            self.target.FillRoundedRectangle(&shape, &self.ink);
            if let Some(edge) = stroke {
                self.ink.SetColor(&color(edge));
                self.target
                    .DrawRoundedRectangle(&shape, &self.ink, 1., None);
            }
        }
    }

    fn text(&self, value: &str, font: &IDWriteTextFormat, area: D2D_RECT_F, rgb: u32) {
        if area.right <= area.left {
            return;
        }
        // SAFETY: DirectWrite consumes the UTF-16 buffer synchronously.
        unsafe {
            self.ink.SetColor(&color(rgb));
            self.target.DrawText(
                &value.encode_utf16().collect::<Vec<_>>(),
                font,
                &area,
                &self.ink,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }
}

fn rect(left: f32, top: f32, right: f32, bottom: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left,
        top,
        right,
        bottom,
    }
}

impl Renderer {
    pub fn new() -> Result<Self> {
        // SAFETY: The UI thread has initialized COM and owns each factory until teardown.
        unsafe {
            let write: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let fonts = Fonts::new(&write, 1.)?;
            Ok(Self {
                factory: D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?,
                write,
                fonts,
                wic: CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?,
                target: None,
                bitmaps: HashMap::new(),
                paths: HashMap::new(),
                size: Default::default(),
                top: 0,
                scale: 1.0,
                grid: false,
                columns: 1,
                heights: HeightIndex::default(),
                scroll: 0,
                brushes: theme::Brushes::new(theme::Palette::current()),
                hover: None,
                hover_time: std::time::Instant::now(),
                alt: false,
                filtered: false,
            })
        }
    }

    pub fn colors(&mut self) {
        self.brushes = theme::Brushes::new(theme::Palette::current());
    }

    pub fn discard(&mut self) {
        self.bitmaps.clear();
        self.target = None;
    }

    pub fn resize(&mut self, width: u32, height: u32, rows: &Rows) {
        let changed = width != self.size.width;
        self.size = D2D_SIZE_U {
            width: width.max(1),
            height: height.max(1),
        };
        if self
            .target
            .as_ref()
            // SAFETY: The target belongs to this window and self.size is live.
            .is_some_and(|t| unsafe { t.Resize(&self.size) }.is_err())
        {
            self.discard();
        }
        if changed {
            self.measure(rows, 0);
        }
        self.clamp();
    }

    pub fn zoom(&mut self, scale: f32) -> Result<()> {
        if self.scale != scale {
            self.fonts = Fonts::new(&self.write, scale)?;
            self.scale = scale;
        }
        Ok(())
    }

    pub fn measure(&mut self, rows: &Rows, first: usize) {
        let s = self.scale;
        self.columns = if self.grid {
            ((self.size.width as f32 / (164. * s)) as usize).clamp(1, 10)
        } else {
            1
        };
        if first == 0 || self.grid {
            self.heights = HeightIndex::default();
        }
        let start = if self.grid { 0 } else { first };
        for _ in start..rows.items.len().div_ceil(self.columns) {
            self.heights
                .push((if self.grid { 182. } else { 80. } * s).ceil() as u32);
        }
        self.clamp();
    }

    pub fn bottom(&self) -> u32 {
        self.size
            .height
            .saturating_sub((32. * self.scale).ceil() as u32)
    }
    pub fn viewport(&self) -> u64 {
        u64::from(self.bottom().saturating_sub(self.top))
    }
    pub fn visible(&self, count: usize) -> std::ops::Range<usize> {
        let first = self.heights.locate(self.scroll) * self.columns;
        let end = if self.viewport() == 0 {
            first
        } else {
            (self.heights.locate(self.scroll + self.viewport() - 1) + 1) * self.columns
        };
        first.min(count)..end.min(count)
    }

    pub fn shortcuts(&self, count: usize) -> std::ops::Range<usize> {
        let mut range = self.visible(count);
        // A partially scrolled card only counts if the entire keycap is visible.
        if !range.is_empty() && self.bounds(range.start).top + 9. * self.scale < self.top as f32 {
            range.start = (range.start + self.columns).min(range.end);
        }
        if !range.is_empty()
            && self.bounds(range.end - 1).top + 31. * self.scale > self.bottom() as f32
        {
            range.end = (range.end - 1) / self.columns * self.columns;
        }
        range.start..range.end.min(range.start + 9)
    }

    fn bounds(&self, index: usize) -> D2D_RECT_F {
        let line = index / self.columns;
        let edge =
            |n| self.top as f32 + (self.heights.prefix(n) as i64 - self.scroll as i64) as f32;
        let width = self.size.width as f32 / self.columns as f32;
        let left = width * (index % self.columns) as f32;
        let margin = if self.grid { 4. } else { 10. } * self.scale;
        rect(
            left + margin,
            edge(line) + 3. * self.scale,
            left + width - margin,
            edge(line + 1) - 3. * self.scale,
        )
    }

    pub fn hit(&self, x: i32, y: i32) -> Option<(usize, Hit)> {
        if y < self.top as i32 || y >= self.bottom() as i32 || x < 0 || x >= self.size.width as i32
        {
            return None;
        }
        let line = self
            .heights
            .locate(self.scroll + (y - self.top as i32) as u64);
        let index = line * self.columns + x as usize * self.columns / self.size.width as usize;
        let r = self.bounds(index);
        let (x, y) = (x as f32, y as f32);
        if !(r.left..r.right).contains(&x) || !(r.top..r.bottom).contains(&y) {
            return None;
        }
        let s = self.scale;
        let quick = (x - r.right) / s + 98.;
        let hit = if x < r.left + 32. * s && y < r.top + 38. * s {
            Hit::Check
        } else if self.hover == Some(index)
            && !self.alt
            && (0.0..90.).contains(&quick)
            && (7.0..37.).contains(&((y - r.top) / s))
        {
            Hit::Quick((quick / 30.) as usize)
        } else {
            Hit::Row
        };
        Some((index, hit))
    }
    pub fn clamp(&mut self) {
        self.scroll = self
            .scroll
            .min(self.heights.total().saturating_sub(self.viewport()));
    }

    fn load(&self, target: &ID2D1HwndRenderTarget, path: &Path) -> Result<ID2D1Bitmap> {
        // SAFETY: WIC reads only the worker-created thumbnail. All COM interfaces
        // and the UTF-16 path stay live for the conversion on this apartment.
        unsafe {
            let decoder = self.wic.CreateDecoderFromFilename(
                &HSTRING::from(path.as_os_str()),
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnLoad,
            )?;
            let frame = decoder.GetFrame(0)?;
            let converter = self.wic.CreateFormatConverter()?;
            converter.Initialize(
                &frame,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )?;
            target.CreateBitmapFromWicBitmap(&converter, None)
        }
    }

    pub fn paint(
        &mut self,
        hwnd: HWND,
        rows: &Rows,
        selected: usize,
        checked: &SelectionSet,
        desktop: &mut Desktop,
        qr_y: i32,
    ) -> Result<()> {
        // SAFETY: The owner calls paint between BeginPaint and EndPaint. Device
        // resources are apartment-local and discarded together on target loss.
        unsafe {
            if self.target.is_none() {
                let props = D2D1_RENDER_TARGET_PROPERTIES {
                    dpiX: 96.0,
                    dpiY: 96.0,
                    ..Default::default()
                };
                self.target = Some(self.factory.CreateHwndRenderTarget(
                    &props,
                    &D2D1_HWND_RENDER_TARGET_PROPERTIES {
                        hwnd,
                        pixelSize: self.size,
                        ..Default::default()
                    },
                )?);
            }
            let target = self.target.as_ref().expect("initialized");
            let p = self.brushes.palette;
            let canvas = Canvas {
                target,
                ink: target.CreateSolidColorBrush(&color(p.text), None)?,
            };
            let text = &canvas.ink;
            let s = self.scale;
            let f = &self.fonts;
            let bottom = self.bottom() as f32;
            let width = self.size.width as f32;
            let visible = self.visible(rows.items.len());
            self.bitmaps
                .retain(|id, _| rows.items[visible.clone()].iter().any(|r| r.item_id == *id));
            target.BeginDraw();
            target.Clear(Some(&color(p.bg)));
            let history = desktop.screen.page == Page::History;
            target.PushAxisAlignedClip(
                &rect(
                    0.,
                    if history {
                        (self.top as f32).min(bottom)
                    } else {
                        0.
                    },
                    width,
                    bottom,
                ),
                D2D1_ANTIALIAS_MODE_ALIASED,
            );
            if !history {
                for e in &desktop.screen.elements {
                    if let Element::Qr(qr) = e {
                        let n = i32::from(qr.width);
                        let step = ((self.size.width as i32 - 20) / (n + 8))
                            .clamp(1, (4.0 * self.scale).ceil().max(3.0) as i32);
                        let left = (self.size.width as i32 - (n + 8) * step) / 2;
                        let extent = ((n + 8) * step) as f32;
                        canvas.round(
                            rect(
                                left as f32,
                                qr_y as f32,
                                left as f32 + extent,
                                qr_y as f32 + extent,
                            ),
                            12. * s,
                            0xffffff,
                            Some(p.border),
                        );
                        text.SetColor(&D2D1_COLOR_F {
                            a: 1.0,
                            ..Default::default()
                        });
                        target.SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED);
                        for (i, &m) in qr.modules.iter().enumerate() {
                            if m != 0 {
                                let x = (left + (i as i32 % n + 4) * step) as f32;
                                let y = (qr_y + (i as i32 / n + 4) * step) as f32;
                                target.FillRectangle(
                                    &rect(x, y, x + step as f32, y + step as f32),
                                    text,
                                );
                            }
                        }
                        target.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                    }
                }
            } else if rows.items.is_empty() {
                let y = self.top as f32 + (self.viewport() as f32 - 136. * s).max(0.) / 2.;
                let x = ((width - 336. * s) / 2.).max(8.);
                let (title, hint) = empty(self.filtered);
                canvas.round(
                    rect(x, y, width - x, y + 130. * s),
                    12. * s,
                    p.card,
                    Some(p.border),
                );
                canvas.text(
                    "\u{e8c8}",
                    &f.icons,
                    rect(width / 2. - 8. * s, y + 18. * s, width, y + 48. * s),
                    p.accent,
                );
                canvas.text(
                    title,
                    &f.title,
                    rect(width / 2. - 55. * s, y + 50. * s, width - x, y + 76. * s),
                    p.text,
                );
                canvas.text(
                    hint,
                    &f.body,
                    rect(x + 25. * s, y + 81. * s, width - x - 12. * s, y + 127. * s),
                    p.muted,
                );
            } else {
                let keys = self.shortcuts(rows.items.len());
                for index in visible {
                    let row = &rows.items[index];
                    let id = row.item_id;
                    let r = self.bounds(index);
                    let (left, top, right) = (r.left, r.top, r.right);
                    let hover = self.hover == Some(index);
                    let focus = selected == index;
                    let bg = if focus {
                        p.selected
                    } else if hover {
                        p.hover
                    } else {
                        p.card
                    };
                    let fg = if focus { p.selected_text } else { p.text };
                    let muted = if focus && p.high { fg } else { p.muted };
                    let accent = if p.high { fg } else { p.accent };
                    canvas.round(r, 8. * s, bg, Some(p.border));
                    if focus {
                        canvas.round(
                            rect(left, top + 12. * s, left + 3. * s, r.bottom - 12. * s),
                            1.5 * s,
                            accent,
                            None,
                        );
                    }
                    let box_x = left + 11. * s;
                    let box_y = top + 13. * s;
                    canvas.round(
                        rect(box_x, box_y, box_x + 15. * s, box_y + 15. * s),
                        3. * s,
                        bg,
                        Some(muted),
                    );
                    if checked.contains(&id) {
                        text.SetColor(&color(accent));
                        let point = |x: f32, y: f32| {
                            let mut point =
                                D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES::default().startPoint;
                            point.X = box_x + x * s;
                            point.Y = box_y + y * s;
                            point
                        };
                        target.DrawLine(point(3., 7.), point(6., 11.), text, 2. * s, None);
                        target.DrawLine(point(6., 11.), point(12., 4.), text, 2. * s, None);
                    }
                    let mut x = left + 36. * s;
                    if !self.bitmaps.contains_key(&id)
                        && let Some(path) = self.paths.get(&id)
                    {
                        match self.load(target, path) {
                            Ok(bitmap) => {
                                self.bitmaps.insert(id, bitmap);
                            }
                            Err(_) => {
                                self.paths.remove(&id);
                                if let Some(session) = &desktop.session
                                    && let Err(e) = session.send(Action::ThumbnailUnavailable {
                                        item_id: id,
                                        content_rev: row.record_rev,
                                    })
                                {
                                    desktop.notify(Notice::Error, e.to_string());
                                }
                            }
                        }
                    }
                    if let Some(bitmap) = self.bitmaps.get(&id) {
                        let size = bitmap.GetSize();
                        let limit = if self.grid {
                            // Limit to the available card width, even in a window
                            // narrower than the scaled padding. Avoid the dynamic
                            // f32::clamp panic path pulling in float formatting.
                            (right - left - 16. * s).min(100. * s).max(1.)
                        } else {
                            52. * s
                        };
                        let ratio = limit / size.width.max(size.height).max(1.);
                        let cx = if self.grid {
                            (left + right) / 2.
                        } else {
                            x + limit / 2.
                        };
                        let cy = top + if self.grid { 83. } else { 37. } * s;
                        let (dx, dy) = (size.width * ratio / 2., size.height * ratio / 2.);
                        let dest = rect(cx - dx, cy - dy, cx + dx, cy + dy);
                        target.DrawBitmap(
                            bitmap,
                            Some(&dest),
                            1.,
                            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                            None,
                        );
                        text.SetColor(&color(p.border));
                        target.DrawRectangle(&dest, text, 1., None);
                        x += 62. * s;
                    }
                    let key = self.alt && keys.contains(&index);
                    // List titles use the remaining width after measuring the badge.
                    // Keep the original first line until that width is known.
                    let budget = if self.grid {
                        ((right - x) / (14.5 * s)).max(5.) as usize
                    } else {
                        usize::MAX
                    };
                    let (title, body, meta) = row_text(row, budget);
                    let badge = if key {
                        (index - keys.start + 1).to_string()
                    } else {
                        meta
                    };
                    let badge_width = if key {
                        24. * s
                    } else {
                        ((badge.chars().count() as f32 * 8.5 + 20.) * s)
                            .min((right - left) * if self.grid { 0.68 } else { 0.48 })
                    };
                    let badge_x = right - 9. * s - badge_width;
                    canvas.round(
                        rect(badge_x, top + 9. * s, right - 9. * s, top + 31. * s),
                        if key { 5. } else { 11. } * s,
                        if p.high { bg } else { p.bg },
                        Some(if key { accent } else { p.border }),
                    );
                    canvas.text(
                        &badge,
                        &f.meta,
                        rect(
                            badge_x + 8. * s,
                            top + 12. * s,
                            right - 10. * s,
                            top + 30. * s,
                        ),
                        if key { accent } else { muted },
                    );
                    if self.grid {
                        let y = if self.bitmaps.contains_key(&id) {
                            top + 142. * s
                        } else {
                            top + 46. * s
                        };
                        canvas.text(
                            &title,
                            &f.title,
                            rect(left + 9. * s, y, right - 8. * s, y + 23. * s),
                            fg,
                        );
                        if y < top + 100. * s {
                            canvas.text(
                                &body,
                                &f.body,
                                rect(
                                    left + 9. * s,
                                    y + 26. * s,
                                    right - 8. * s,
                                    r.bottom - 6. * s,
                                ),
                                muted,
                            );
                        }
                    } else {
                        let edge = badge_x - 6. * s;
                        let title = if row.kind == HistoryKind::File {
                            sc_ui_core::trim_middle(
                                &title,
                                ((edge - x) / (14.5 * s)).max(1.) as usize,
                            )
                        } else {
                            title
                        };
                        canvas.text(
                            &title,
                            &f.title,
                            rect(x, top + 9. * s, edge, top + 31. * s),
                            fg,
                        );
                        canvas.text(
                            &body,
                            &f.body,
                            rect(x, top + 33. * s, right - 10. * s, r.bottom - 4. * s),
                            muted,
                        );
                    }
                    if hover && !self.alt {
                        let origin = right - 98. * s;
                        let progress = (self.hover_time.elapsed().as_secs_f32() * 8.).min(1.);
                        for i in 0..12 {
                            let a = i as f32 / 12.;
                            text.SetColor(&D2D1_COLOR_F { a, ..color(bg) });
                            let x = origin - 24. * s + i as f32 * 2. * s;
                            target.FillRectangle(
                                &rect(x, top + 6. * s, x + 2. * s, top + 38. * s),
                                text,
                            );
                        }
                        canvas.round(
                            rect(origin, top + 6. * s, right - 4. * s, top + 38. * s),
                            5. * s,
                            bg,
                            None,
                        );
                        let icons = [
                            "\u{e8c8}",
                            if row.starred { "\u{e735}" } else { "\u{e734}" },
                            if row.deleted { "\u{e7a7}" } else { "\u{e74d}" },
                        ];
                        for (i, icon) in icons.iter().enumerate() {
                            let x = origin + i as f32 * 30. * s;
                            canvas.round(
                                rect(x, top + 8. * s, x + 28. * s, top + 36. * s),
                                6. * s,
                                if p.high { bg } else { p.card },
                                Some(p.border),
                            );
                            let tint = if p.high {
                                fg
                            } else if i == 2 && !row.deleted {
                                p.danger
                            } else {
                                p.accent
                            };
                            text.SetColor(&D2D1_COLOR_F {
                                a: progress,
                                ..color(tint)
                            });
                            target.DrawText(
                                &icon.encode_utf16().collect::<Vec<_>>(),
                                &f.icons,
                                &rect(x + 6. * s, top + 14. * s, x + 27. * s, top + 34. * s),
                                text,
                                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                                DWRITE_MEASURING_MODE_NATURAL,
                            );
                        }
                    }
                }
            }
            target.PopAxisAlignedClip();
            let end = self.size.height as f32;
            canvas.round(rect(0., bottom, width, end), 0., p.card, Some(p.border));
            let (state, label) = status(&desktop.screen.runtime);
            let dot = if p.high {
                p.text
            } else {
                match state {
                    Connection::Online => 0x249b70,
                    Connection::Paused => 0xd58424,
                    Connection::Offline => p.muted,
                    Connection::Error => p.danger,
                }
            };
            canvas.round(
                rect(12. * s, bottom + 12. * s, 20. * s, bottom + 20. * s),
                4. * s,
                dot,
                None,
            );
            if let Some(toast) = &desktop.toast {
                canvas.round(
                    rect(26. * s, bottom + 3. * s, width - 7. * s, end - 3. * s),
                    13. * s,
                    p.bg,
                    Some(p.border),
                );
                canvas.text(
                    &toast.text,
                    &f.meta,
                    rect(36. * s, bottom + 8. * s, width - 34. * s, end),
                    if toast.kind == Notice::Error {
                        p.danger
                    } else {
                        p.text
                    },
                );
                canvas.text(
                    "×",
                    &f.title,
                    rect(width - 27. * s, bottom + 5. * s, width, end),
                    p.text,
                );
            } else {
                let label = if desktop.busy() {
                    "正在连接…".to_owned()
                } else if state == Connection::Online {
                    format!("{label} · 待同步 {}", desktop.screen.runtime.pending)
                } else {
                    label.into()
                };
                canvas.text(
                    &label,
                    &f.meta,
                    rect(29. * s, bottom + 8. * s, width, end),
                    p.text,
                );
                if history && width > 475. * s {
                    canvas.text(
                        "↑↓ 选择    Enter 粘贴    Shift+Enter 纯文本    Esc 关闭",
                        &f.meta,
                        rect(width - 307. * s, bottom + 8. * s, width - 6. * s, end),
                        p.muted,
                    );
                }
            }
            target.EndDraw(None, None)
        }
    }
}
