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
    format: IDWriteTextFormat,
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
    palette: Palette,
}

struct Palette {
    background: D2D1_COLOR_F,
    text: D2D1_COLOR_F,
    selection: D2D1_COLOR_F,
    selected_text: D2D1_COLOR_F,
}

fn sys(index: SYS_COLOR_INDEX) -> D2D1_COLOR_F {
    // SAFETY: A read-only query with a documented system color index.
    let color = unsafe { GetSysColor(index) };
    let component = |shift: u32| ((color >> shift) & 255) as f32 / 255.0;
    D2D1_COLOR_F {
        r: component(0),
        g: component(8),
        b: component(16),
        a: 1.0,
    }
}

impl Palette {
    fn current() -> Self {
        let mut hc = HIGHCONTRASTW {
            cbSize: size_of::<HIGHCONTRASTW>() as u32,
            ..Default::default()
        };
        // SAFETY: The OS writes one HIGHCONTRASTW of the size given in cbSize.
        let _ = unsafe {
            SystemParametersInfoW(
                SPI_GETHIGHCONTRAST,
                hc.cbSize,
                Some((&raw mut hc).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
        };
        let high = hc.dwFlags.contains(HCF_HIGHCONTRASTON);
        Self {
            background: sys(COLOR_WINDOW),
            text: sys(COLOR_WINDOWTEXT),
            selection: if high {
                sys(COLOR_HIGHLIGHT)
            } else {
                D2D1_COLOR_F {
                    r: 0.86,
                    g: 0.92,
                    b: 1.0,
                    a: 1.0,
                }
            },
            selected_text: if high {
                sys(COLOR_HIGHLIGHTTEXT)
            } else {
                D2D1_COLOR_F {
                    r: 0.05,
                    g: 0.13,
                    b: 0.24,
                    a: 1.0,
                }
            },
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
            let format = write.CreateTextFormat(
                w!("Segoe UI"),
                None,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                16.0,
                w!(""),
            )?;
            Ok(Self {
                factory: D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?,
                write,
                format,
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
                palette: Palette::current(),
            })
        }
    }

    pub fn colors(&mut self) {
        self.palette = Palette::current();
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
            // SAFETY: The text format remains on the window's UI apartment.
            self.format = unsafe {
                self.write.CreateTextFormat(
                    w!("Segoe UI"),
                    None,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    16.0 * scale,
                    w!(""),
                )?
            };
            self.scale = scale;
        }
        Ok(())
    }

    pub fn measure(&mut self, rows: &Rows, first: usize) {
        let s = self.scale;
        if self.grid {
            self.columns = ((self.size.width as f32 / (160.0 * s)) as usize).clamp(2, 10);
            self.heights = HeightIndex::new(std::iter::repeat_n(
                (174.0 * s) as u32,
                rows.items.len().div_ceil(self.columns),
            ));
            self.clamp();
            return;
        }
        self.columns = 1;
        if first == 0 {
            self.heights = HeightIndex::default();
        }
        for row in &rows.items[first..] {
            let height = if row.kind == HistoryKind::Image {
                96.0 * s
            } else {
                let text: Vec<_> = label(row).encode_utf16().collect();
                let width = (self.size.width as f32 - 70.0 * s).max(1.0);
                let mut metrics = DWRITE_TEXT_METRICS::default();
                // SAFETY: DirectWrite borrows the UTF-16 slice and writes one metrics struct.
                unsafe {
                    let _ = self
                        .write
                        .CreateTextLayout(&text, &self.format, width, 120.0 * s)
                        .and_then(|layout| layout.GetMetrics(&mut metrics));
                }
                (metrics.height + 24.0 * s).clamp(48.0 * s, 144.0 * s)
            };
            self.heights.push(height.ceil() as u32);
        }
        self.clamp();
    }

    pub fn viewport(&self) -> u64 {
        u64::from(self.size.height.saturating_sub(self.top))
    }
    pub fn visible(&self, count: usize) -> std::ops::Range<usize> {
        let first = self.heights.locate(self.scroll) * self.columns;
        let end = (self.heights.locate(self.scroll + self.viewport()) + 1) * self.columns;
        first.min(count)..end.min(count)
    }
    pub fn hit(&self, x: i32, y: i32) -> Option<(usize, bool)> {
        if y < self.top as i32 || x < 0 || x >= self.size.width as i32 {
            return None;
        }
        let line = self
            .heights
            .locate(self.scroll + (y - self.top as i32) as u64);
        let w = self.size.width as f32 / self.columns as f32;
        let column = (x as f32 / w) as usize;
        Some((
            line * self.columns + column,
            x as f32 - column as f32 * w < 40.0 * self.scale,
        ))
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
        desktop: &Desktop,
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
            let text = target.CreateSolidColorBrush(&self.palette.text, None)?;
            let highlight = target.CreateSolidColorBrush(&self.palette.selection, None)?;
            let active = target.CreateSolidColorBrush(&self.palette.selected_text, None)?;
            let width = self.size.width as f32;
            let visible = self.visible(rows.items.len());
            self.bitmaps
                .retain(|id, _| rows.items[visible.clone()].iter().any(|r| r.item_id == *id));
            target.BeginDraw();
            target.Clear(Some(&self.palette.background));
            if desktop.screen.page != Page::History {
                for e in &desktop.screen.elements {
                    if let Element::Qr(qr) = e {
                        let n = i32::from(qr.width);
                        let step = ((self.size.width as i32 - 20) / (n + 8))
                            .clamp(1, (4.0 * self.scale).ceil().max(3.0) as i32);
                        let left = (self.size.width as i32 - (n + 8) * step) / 2;
                        let extent = ((n + 8) * step) as f32;
                        let white = D2D1_COLOR_F {
                            r: 1.0,
                            g: 1.0,
                            b: 1.0,
                            a: 1.0,
                        };
                        text.SetColor(&white);
                        target.FillRectangle(
                            &rect(
                                left as f32,
                                qr_y as f32,
                                left as f32 + extent,
                                qr_y as f32 + extent,
                            ),
                            &text,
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
                                    &text,
                                );
                            }
                        }
                        target.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                    }
                }
                return target.EndDraw(None, None);
            }
            let s = self.scale;
            let card = width / self.columns as f32;
            target.PushAxisAlignedClip(
                &rect(
                    0.0,
                    self.top as f32,
                    width,
                    self.size.height.max(self.top) as f32,
                ),
                D2D1_ANTIALIAS_MODE_ALIASED,
            );
            for index in visible {
                let row = &rows.items[index];
                let line = index / self.columns;
                let edge = |n| {
                    self.top as f32 + (self.heights.prefix(n) as i64 - self.scroll as i64) as f32
                };
                let (top, bottom) = (edge(line), edge(line + 1));
                let x = card * (index % self.columns) as f32;
                let right = x + card - 6.0 * s;
                let brush = if index == selected {
                    target.FillRectangle(&rect(x + 4.0 * s, top, right, bottom - 2.0), &highlight);
                    &active
                } else {
                    &text
                };
                let mut left = x + 42.0 * s;
                let mut text_y = top + 10.0 * s;
                let id = row.item_id;
                let square = rect(x + 14.0 * s, top + 14.0 * s, x + 30.0 * s, top + 30.0 * s);
                target.DrawRectangle(&square, brush, s, None);
                if checked.contains(&id) {
                    target.FillRectangle(
                        &rect(
                            square.left + 3.0 * s,
                            square.top + 3.0 * s,
                            square.right - 3.0 * s,
                            square.bottom - 3.0 * s,
                        ),
                        brush,
                    );
                }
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
                                caption(hwnd, &e.to_string());
                            }
                        }
                    }
                }
                if let Some(bitmap) = self.bitmaps.get(&id) {
                    let size = bitmap.GetSize();
                    let limit = if self.grid {
                        (card - 52.0 * s).clamp(1.0, 120.0 * s)
                    } else {
                        72.0 * s
                    };
                    let scale = limit / size.width.max(size.height).max(1.0);
                    let dest = rect(
                        left,
                        top + 10.0 * s,
                        left + size.width * scale,
                        top + 10.0 * s + size.height * scale,
                    );
                    target.DrawBitmap(
                        bitmap,
                        Some(&dest),
                        1.0,
                        D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                        None,
                    );
                    if self.grid {
                        left = x + 10.0 * s;
                        text_y = top + 138.0 * s;
                    } else {
                        left += 86.0 * s;
                    }
                }
                let content: Vec<_> = label(row).encode_utf16().collect();
                target.DrawText(
                    &content,
                    &self.format,
                    &rect(left, text_y, right.max(left + 1.0), bottom - 6.0 * s),
                    brush,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }
            target.PopAxisAlignedClip();
            target.EndDraw(None, None)
        }
    }
}
