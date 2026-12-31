use super::*;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use windows::Win32::Graphics::{
    Direct2D::{Common::*, *},
    DirectWrite::*,
    Imaging::*,
};

pub const TOP: u32 = 50;
pub struct Renderer {
    factory: ID2D1Factory,
    write: IDWriteFactory,
    format: IDWriteTextFormat,
    wic: IWICImagingFactory,
    target: Option<ID2D1HwndRenderTarget>,
    bitmaps: HashMap<ItemId, ID2D1Bitmap>,
    pub paths: HashMap<ItemId, PathBuf>,
    pub size: D2D_SIZE_U,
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

    pub fn measure(&mut self, rows: &Rows, first: usize) {
        if first == 0 {
            self.heights = HeightIndex::default();
        }
        for row in &rows.items[first..] {
            let height = if row.kind == HistoryKind::Image {
                96
            } else {
                let text: Vec<_> = label(row).encode_utf16().collect();
                let width = self.size.width.saturating_sub(44).max(1) as f32;
                let mut metrics = DWRITE_TEXT_METRICS::default();
                // SAFETY: DirectWrite borrows the UTF-16 slice and writes one metrics struct.
                unsafe {
                    let _ = self
                        .write
                        .CreateTextLayout(&text, &self.format, width, 120.0)
                        .and_then(|layout| layout.GetMetrics(&mut metrics));
                }
                (metrics.height.ceil() as u32 + 24).clamp(48, 144)
            };
            self.heights.push(height);
        }
        self.clamp();
    }

    pub fn viewport(&self) -> u64 {
        u64::from(self.size.height.saturating_sub(TOP))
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
        session: &Session,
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
            let first = self.heights.locate(self.scroll);
            let end =
                (self.heights.locate(self.scroll + self.viewport()) + 1).min(rows.items.len());
            self.bitmaps
                .retain(|id, _| rows.items[first..end].iter().any(|r| r.item_id == *id));
            target.BeginDraw();
            target.Clear(Some(&self.palette.background));
            target.PushAxisAlignedClip(
                &rect(0.0, TOP as f32, width, self.size.height.max(TOP) as f32),
                D2D1_ANTIALIAS_MODE_ALIASED,
            );
            for (index, row) in rows.items.iter().enumerate().take(end).skip(first) {
                let edge =
                    |n| TOP as f32 + (self.heights.prefix(n) as i64 - self.scroll as i64) as f32;
                let (top, bottom) = (edge(index), edge(index + 1));
                let brush = if index == selected {
                    target.FillRectangle(&rect(8.0, top, width - 8.0, bottom - 2.0), &highlight);
                    &active
                } else {
                    &text
                };
                let mut left = 22.0;
                let id = row.item_id;
                if !self.bitmaps.contains_key(&id)
                    && let Some(path) = self.paths.get(&id)
                {
                    match self.load(target, path) {
                        Ok(bitmap) => {
                            self.bitmaps.insert(id, bitmap);
                        }
                        Err(_) => {
                            self.paths.remove(&id);
                            let _ = session.send(Action::ThumbnailUnavailable {
                                item_id: id,
                                content_rev: row.record_rev,
                            });
                        }
                    }
                }
                if let Some(bitmap) = self.bitmaps.get(&id) {
                    let size = bitmap.GetSize();
                    let scale = 72.0 / size.width.max(size.height).max(1.0);
                    let dest = rect(
                        left,
                        top + 10.0,
                        left + size.width * scale,
                        top + 10.0 + size.height * scale,
                    );
                    target.DrawBitmap(
                        bitmap,
                        Some(&dest),
                        1.0,
                        D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                        None,
                    );
                    left += 86.0;
                }
                let content: Vec<_> = label(row).encode_utf16().collect();
                target.DrawText(
                    &content,
                    &self.format,
                    &rect(left, top + 10.0, width - 22.0, bottom - 8.0),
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
