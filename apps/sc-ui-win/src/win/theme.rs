use super::*;
use windows::core::PCWSTR;

#[link(name = "advapi32")]
unsafe extern "system" {
    fn RegGetValueW(
        key: isize,
        path: PCWSTR,
        value: PCWSTR,
        flags: u32,
        ty: *mut u32,
        data: *mut u32,
        size: *mut u32,
    ) -> i32;
}
#[link(name = "dwmapi")]
unsafe extern "system" {
    fn DwmSetWindowAttribute(hwnd: HWND, attribute: u32, value: *const i32, size: u32) -> i32;
}
#[link(name = "uxtheme")]
unsafe extern "system" {
    fn SetWindowTheme(hwnd: HWND, app: PCWSTR, class: PCWSTR) -> i32;
}

#[derive(Clone, Copy)]
pub struct Palette {
    pub bg: u32,
    pub card: u32,
    pub border: u32,
    pub hover: u32,
    pub selected: u32,
    pub accent: u32,
    pub text: u32,
    pub muted: u32,
    pub selected_text: u32,
    pub danger: u32,
    pub high: bool,
    dark: bool,
}

impl Palette {
    pub fn current() -> Self {
        let mut hc = HIGHCONTRASTW {
            cbSize: size_of::<HIGHCONTRASTW>() as u32,
            ..Default::default()
        };
        // SAFETY: Both system queries write into correctly sized stack values.
        unsafe {
            let _ = SystemParametersInfoW(
                SPI_GETHIGHCONTRAST,
                hc.cbSize,
                Some((&raw mut hc).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            );
            if hc.dwFlags.contains(HCF_HIGHCONTRASTON) {
                let sys = |id| GetSysColor(id).swap_bytes() >> 8;
                let bg = sys(COLOR_WINDOW);
                let text = sys(COLOR_WINDOWTEXT);
                return Self {
                    bg,
                    card: bg,
                    border: text,
                    hover: bg,
                    selected: sys(COLOR_HIGHLIGHT),
                    accent: sys(COLOR_HIGHLIGHT),
                    text,
                    muted: text,
                    selected_text: sys(COLOR_HIGHLIGHTTEXT),
                    danger: text,
                    high: true,
                    dark: false,
                };
            }
            let mut light = 1;
            let dark = RegGetValueW(
                -2147483647, // HKEY_CURRENT_USER (sign extended)
                w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
                w!("AppsUseLightTheme"),
                0x10,
                std::ptr::null_mut(),
                &mut light,
                &mut 4,
            ) == 0
                && light == 0;
            if dark {
                Self {
                    bg: 0x1c1c1c,
                    card: 0x272727,
                    border: 0x353535,
                    hover: 0x2e2e2e,
                    selected: 0x1e324a,
                    accent: 0x60cdff,
                    text: 0xf2f2f2,
                    muted: 0xa6a6a6,
                    selected_text: 0xf2f2f2,
                    danger: 0xff9999,
                    high: false,
                    dark,
                }
            } else {
                Self {
                    bg: 0xf3f3f3,
                    card: 0xffffff,
                    border: 0xe5e5e5,
                    hover: 0xf9f9f9,
                    selected: 0xebf3ff,
                    accent: 0x0067c0,
                    text: 0x1a1a1a,
                    muted: 0x616161,
                    selected_text: 0x1a1a1a,
                    danger: 0xb42318,
                    high: false,
                    dark,
                }
            }
        }
    }

    pub fn apply(self, hwnd: HWND) {
        let theme = if self.high {
            PCWSTR::null()
        } else if self.dark {
            w!("DarkMode_Explorer")
        } else {
            w!("Explorer")
        };
        // SAFETY: Theme strings are static and copied by the owning HWND.
        unsafe {
            SetWindowTheme(hwnd, theme, PCWSTR::null());
        }
    }

    pub fn window(self, hwnd: HWND) {
        self.apply(hwnd);
        // SAFETY: DWM reads DWORD values synchronously. Older systems ignore unsupported attributes.
        unsafe {
            let dark = i32::from(self.dark);
            if DwmSetWindowAttribute(hwnd, 20, &dark, 4) < 0 {
                DwmSetWindowAttribute(hwnd, 19, &dark, 4);
            }
            DwmSetWindowAttribute(hwnd, 33, &2, 4);
        }
    }
}

fn native(rgb: u32) -> COLORREF {
    COLORREF(rgb.swap_bytes() >> 8)
}

pub struct Brushes {
    pub palette: Palette,
    base: HBRUSH,
    edit: HBRUSH,
}

impl Brushes {
    pub fn new(p: Palette) -> Self {
        // SAFETY: These two solid brushes are owned until the palette changes.
        unsafe {
            Self {
                palette: p,
                base: CreateSolidBrush(native(p.bg)),
                edit: CreateSolidBrush(native(p.card)),
            }
        }
    }

    pub fn color(&self, dc: HDC, input: bool, danger: bool) -> LRESULT {
        let p = self.palette;
        // SAFETY: WM_CTLCOLOR* lends the DC only for this synchronous reply.
        unsafe {
            SetTextColor(dc, native(if danger { p.danger } else { p.text }));
            SetBkColor(dc, native(if input { p.card } else { p.bg }));
        }
        LRESULT(if input { self.edit } else { self.base }.0 as isize)
    }
}

impl Drop for Brushes {
    fn drop(&mut self) {
        // SAFETY: No child retains these brushes after painting.
        unsafe {
            let _ = DeleteObject(self.base.into());
            let _ = DeleteObject(self.edit.into());
        }
    }
}
