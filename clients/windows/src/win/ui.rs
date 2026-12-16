//! The Freefall look: Inter, Liquid Glass over a scene of colour lights, and
//! GDI text. The look follows the kit at
//! <https://github.com/bilalgursen/liquid-glass>: clear glass bends the scene
//! behind it, frosted panes (cards, the input) tint what lies behind them and
//! pull it towards their rim, and every glass body carries a rim light, a
//! soft shadow and its own hover state.
//!
//! The static glass of a window is painted once into a cached 32-bit DIB: the
//! scene, the shadows, the frosted panes, the clear pills, the droplets and
//! the text. A repaint only blits the invalid part, so the 60 fps hover
//! transitions and the working pulse never repaint the whole window; a button
//! draws itself into a small DIB on the frames it animates.
//!
//! Only the tray thread (the UI thread) touches this module.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::path::Path;
use std::ptr::null_mut;
use std::sync::OnceLock;
use std::time::Instant;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    AddFontResourceExW, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BitBlt, CreateCompatibleDC,
    CreateDIBSection, CreateFontW, CreateSolidBrush, DIB_RGB_COLORS, DRAW_TEXT_FORMAT, DeleteDC,
    DeleteObject, DrawTextW, FONT_CHARSET, FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION,
    FONT_QUALITY, FR_PRIVATE, GetDC, GetTextFaceW, HBRUSH, HBITMAP, HDC, HFONT, HGDIOBJ,
    InvalidateRect, ReleaseDC, SRCCOPY, ScreenToClient, SelectObject, SetBkMode, SetTextColor,
    TRANSPARENT,
};
use windows::Win32::UI::Controls::DRAWITEMSTRUCT;
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetWindowRect, GetWindowTextW, IsChild, KillTimer, SetTimer,
};

use crate::agent::{Phase, Status};
use crate::win::tray::{IDCANCEL, IDOK, Kind, ONBOARD_DEMO, ONBOARD_QUIT};

// ---- GDI+ flat API -------------------------------------------------------------------------

type Gp = *mut c_void;

#[repr(C)]
struct StartupInput {
    version: u32,
    callback: *mut c_void,
    suppress_bg: i32,
    suppress_codecs: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct PointF {
    x: f32,
    y: f32,
}

#[link(name = "gdiplus")]
unsafe extern "system" {
    fn GdiplusStartup(token: *mut usize, input: *const StartupInput, output: *mut c_void) -> i32;
    fn GdipCreateFromHDC(hdc: *mut c_void, graphics: *mut Gp) -> i32;
    fn GdipDeleteGraphics(graphics: Gp) -> i32;
    fn GdipSetSmoothingMode(graphics: Gp, mode: i32) -> i32;
    fn GdipCreatePath(mode: i32, path: *mut Gp) -> i32;
    fn GdipDeletePath(path: Gp) -> i32;
    fn GdipAddPathArc(path: Gp, x: f32, y: f32, w: f32, h: f32, start: f32, sweep: f32) -> i32;
    fn GdipAddPathEllipse(path: Gp, x: f32, y: f32, w: f32, h: f32) -> i32;
    fn GdipAddPathBezier(
        path: Gp,
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        x3: f32,
        y3: f32,
        x4: f32,
        y4: f32,
    ) -> i32;
    fn GdipClosePathFigure(path: Gp) -> i32;
    fn GdipFillPath(graphics: Gp, brush: Gp, path: Gp) -> i32;
    fn GdipDrawPath(graphics: Gp, pen: Gp, path: Gp) -> i32;
    fn GdipCreateSolidFill(color: u32, brush: *mut Gp) -> i32;
    fn GdipDeleteBrush(brush: Gp) -> i32;
    fn GdipCreatePen1(color: u32, width: f32, unit: i32, pen: *mut Gp) -> i32;
    fn GdipDeletePen(pen: Gp) -> i32;
    fn GdipCreateLineBrush(
        p1: *const PointF,
        p2: *const PointF,
        c1: u32,
        c2: u32,
        wrap: i32,
        brush: *mut Gp,
    ) -> i32;
}

// ---- Palette --------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    /// The scene behind the glass: a deep wall and four colour lights.
    pub base: u32,
    pub scene: [u32; 4],
    /// Frosted glass: the tint colour and how much of the scene it hides
    /// (85% white on light, 62% of dark grey on dark, as the kit's cards).
    pub frost: u32,
    pub frost_tint: f32,
    pub ink: u32,
    pub ink2: u32,
    pub ink3: u32,
    pub accent: u32,
    pub accent_hi: u32,
    pub accent_lo: u32,
    pub ok: u32,
    pub warn: u32,
    pub bad: u32,
    /// The frosted colour a native EDIT child sits on: the frosted glass
    /// averaged over the pane, so the pane's rim fades into the EDIT.
    pub card: u32,
    pub field: u32,
}

const LIGHT: Palette = Palette {
    dark: false,
    base: 0xE9EEF9,
    scene: [0x7CB8FF, 0xB79CFF, 0xFFC48C, 0xFF9DC2],
    frost: 0xFFFFFF,
    frost_tint: 0.85,
    ink: 0x0E1118,
    ink2: 0x485062,
    ink3: 0x6C7385,
    accent: 0xFF6233,
    accent_hi: 0xFF8F61,
    accent_lo: 0xE34A1C,
    ok: 0x16A36A,
    warn: 0xE09600,
    bad: 0xE3365A,
    card: 0xFDF7F8,
    field: 0xF3F7FF,
};

const DARK: Palette = Palette {
    dark: true,
    base: 0x060912,
    scene: [0x2DD4F0, 0x8B5CF6, 0xEC4899, 0x2563EB],
    frost: 0x282828,
    frost_tint: 0.62,
    ink: 0xF5F7FB,
    ink2: 0xB9C1D2,
    ink3: 0x97A0B4,
    accent: 0xFF6233,
    accent_hi: 0xFF9C73,
    accent_lo: 0xF0582B,
    ok: 0x34D399,
    warn: 0xFFBB2E,
    bad: 0xFF5577,
    card: 0x362F53,
    field: 0x284360,
};

pub fn argb(hex: u32, alpha: f32) -> u32 {
    let a = (alpha.clamp(0.0, 1.0) * 255.0).round() as u32;
    (a << 24) | (hex & 0x00FF_FFFF)
}

pub fn colorref(hex: u32) -> COLORREF {
    COLORREF(((hex & 0xFF) << 16) | (hex & 0xFF00) | ((hex >> 16) & 0xFF))
}

fn lerp(a: u32, b: u32, t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    let mix = |shift: u32| {
        let x = ((a >> shift) & 0xFF) as f32;
        let y = ((b >> shift) & 0xFF) as f32;
        ((x + (y - x) * t).round() as u32) << shift
    };
    0xFF00_0000 | mix(16) | mix(8) | mix(0)
}

fn is_dark_system() -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    let key = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
    let value = wide("AppsUseLightTheme");
    let mut v: u32 = 1;
    let mut size = 4u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as *mut c_void),
            Some(&mut size),
        )
    };
    status.is_ok() && v == 0
}

/// The palette once: `FREEFALL_UI_THEME=dark|light` overrides the system.
pub fn palette() -> Palette {
    static THEME: OnceLock<bool> = OnceLock::new();
    let dark = *THEME.get_or_init(|| match std::env::var("FREEFALL_UI_THEME").as_deref() {
        Ok("dark") => true,
        Ok("light") => false,
        _ => is_dark_system(),
    });
    if dark { DARK } else { LIGHT }
}

// ---- Fonts ----------------------------------------------------------------------------------

static FACE: OnceLock<String> = OnceLock::new();

/// The Inter faces by weight: the bundled OpenType files name their families
/// "Inter", "Inter Medium" and "Inter SemiBold".
struct Faces {
    regular: String,
    medium: String,
    semi: String,
}

static FACES: OnceLock<Faces> = OnceLock::new();

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn face_available(name: &str) -> bool {
    unsafe {
        let f = wide(name);
        let hf = CreateFontW(
            -16,
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            FONT_CHARSET(1),
            FONT_OUTPUT_PRECISION(0),
            FONT_CLIP_PRECISION(0),
            FONT_QUALITY(5),
            0,
            PCWSTR(f.as_ptr()),
        );
        if hf.0.is_null() {
            return false;
        }
        let hdc = GetDC(None);
        let old = SelectObject(hdc, HGDIOBJ(hf.0));
        let mut buf = [0u16; 64];
        let n = GetTextFaceW(hdc, Some(&mut buf));
        SelectObject(hdc, old);
        ReleaseDC(None, hdc);
        let _ = DeleteObject(HGDIOBJ(hf.0));
        n > 0 && String::from_utf16_lossy(&buf[..n as usize]).eq_ignore_ascii_case(name)
    }
}

/// Load the bundled Inter weights (private to this process), then pick Inter
/// (bundled or installed) or Segoe UI for each text weight.
pub fn load_fonts(exe_dir: &Path) {
    for name in ["Inter-Regular.otf", "Inter-Medium.otf", "Inter-SemiBold.otf"] {
        let p = exe_dir.join("fonts").join(name);
        if p.is_file() {
            let w = wide(&p.to_string_lossy());
            unsafe {
                let _ = AddFontResourceExW(PCWSTR(w.as_ptr()), FR_PRIVATE, None);
            }
        }
    }
    let regular = ["Inter", "Segoe UI"]
        .into_iter()
        .find(|n| face_available(n))
        .unwrap_or("Segoe UI")
        .to_string();
    // An installed Inter with real weights keeps the family "Inter" for all
    // of them, so a missing "Inter Medium" falls back to "Inter".
    let pick = |name: &str| {
        if face_available(name) { name.to_string() } else { regular.clone() }
    };
    let _ = FACES.set(Faces {
        medium: pick("Inter Medium"),
        semi: pick("Inter SemiBold"),
        regular: regular.clone(),
    });
    let _ = FACE.set(regular);
}

fn face_for(weight: u16) -> &'static str {
    match FACES.get() {
        Some(f) if weight >= 600 => &f.semi,
        Some(f) if weight >= 500 => &f.medium,
        Some(f) => &f.regular,
        None => face(),
    }
}

/// The face the dialog controls use (Inter when available).
pub fn face() -> &'static str {
    FACE.get().map(String::as_str).unwrap_or("Segoe UI")
}

thread_local! {
    static FONTS: RefCell<HashMap<(u16, i32), HFONT>> = RefCell::new(HashMap::new());
    static BRUSHES: RefCell<HashMap<u32, HBRUSH>> = RefCell::new(HashMap::new());
}

pub fn font(weight: u16, px: i32) -> HFONT {
    let px = px.max(6);
    FONTS.with(|f| {
        let mut f = f.borrow_mut();
        if let Some(&h) = f.get(&(weight, px)) {
            return h;
        }
        let w = wide(face_for(weight));
        let hf = unsafe {
            CreateFontW(
                -px,
                0,
                0,
                0,
                weight as i32,
                0,
                0,
                0,
                FONT_CHARSET(1),
                FONT_OUTPUT_PRECISION(0),
                FONT_CLIP_PRECISION(0),
                FONT_QUALITY(5),
                0,
                PCWSTR(w.as_ptr()),
            )
        };
        f.insert((weight, px), hf);
        hf
    })
}

/// A cached solid brush for a control background (WM_CTLCOLOR*).
pub fn brush(hex: u32) -> HBRUSH {
    BRUSHES.with(|b| {
        let mut b = b.borrow_mut();
        if let Some(&h) = b.get(&hex) {
            return h;
        }
        let h = unsafe { CreateSolidBrush(colorref(hex)) };
        b.insert(hex, h);
        h
    })
}

// ---- Text -----------------------------------------------------------------------------------

const DT_CENTER: u32 = 1;
const DT_VCENTER: u32 = 4;
const DT_SINGLELINE: u32 = 0x20;
const DT_CALCRECT: u32 = 0x400;
const DT_NOPREFIX: u32 = 0x800;
const DT_END_ELLIPSIS: u32 = 0x8000;

fn draw_text(hdc: HDC, text: &str, rect: RECT, px: i32, weight: u16, color: u32, align: u32) -> RECT {
    let mut buf = wide(text);
    let mut rc = rect;
    let hf = font(weight, px);
    unsafe {
        let old = SelectObject(hdc, HGDIOBJ(hf.0));
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, colorref(color));
        let flags = align | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS;
        let _ = DrawTextW(hdc, &mut buf, &mut rc, DRAW_TEXT_FORMAT(flags));
        SelectObject(hdc, old);
    }
    rc
}

fn measure(hdc: HDC, text: &str, px: i32, weight: u16) -> i32 {
    let mut buf = wide(text);
    let mut rc = RECT::default();
    let hf = font(weight, px);
    unsafe {
        let old = SelectObject(hdc, HGDIOBJ(hf.0));
        SetBkMode(hdc, TRANSPARENT);
        let _ = DrawTextW(
            hdc,
            &mut buf,
            &mut rc,
            DRAW_TEXT_FORMAT(DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX),
        );
        SelectObject(hdc, old);
    }
    rc.right - rc.left
}

// ---- Pixels ---------------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Rgb {
    r: f32,
    g: f32,
    b: f32,
}

const WHITE: Rgb = Rgb { r: 255.0, g: 255.0, b: 255.0 };
const BLACK: Rgb = Rgb { r: 0.0, g: 0.0, b: 0.0 };

impl Rgb {
    fn of(hex: u32) -> Rgb {
        Rgb {
            r: ((hex >> 16) & 0xFF) as f32,
            g: ((hex >> 8) & 0xFF) as f32,
            b: (hex & 0xFF) as f32,
        }
    }

    fn mix(self, other: Rgb, t: f32) -> Rgb {
        let t = t.clamp(0.0, 1.0);
        Rgb {
            r: self.r + (other.r - self.r) * t,
            g: self.g + (other.g - self.g) * t,
            b: self.b + (other.b - self.b) * t,
        }
    }

    fn saturate(self, k: f32) -> Rgb {
        let l = 0.2126 * self.r + 0.7152 * self.g + 0.0722 * self.b;
        Rgb {
            r: (l + (self.r - l) * k).clamp(0.0, 255.0),
            g: (l + (self.g - l) * k).clamp(0.0, 255.0),
            b: (l + (self.b - l) * k).clamp(0.0, 255.0),
        }
    }
}

/// A 32-bit top-down DIB (BGRA in memory) we write pixel by pixel.
struct Pixels {
    bits: *mut u8,
    w: i32,
    h: i32,
}

impl Pixels {
    /// SAFETY: `bits` points at `w` × `h` 32-bit pixels, 4 bytes apart.
    unsafe fn new(bits: *mut c_void, w: i32, h: i32) -> Pixels {
        Pixels { bits: bits as *mut u8, w: w.max(0), h: h.max(0) }
    }

    #[inline]
    fn put(&mut self, x: i32, y: i32, c: Rgb) {
        if x < 0 || y < 0 || x >= self.w || y >= self.h {
            return;
        }
        let i = ((y * self.w + x) * 4) as usize;
        unsafe {
            *self.bits.add(i) = c.b.round().clamp(0.0, 255.0) as u8;
            *self.bits.add(i + 1) = c.g.round().clamp(0.0, 255.0) as u8;
            *self.bits.add(i + 2) = c.r.round().clamp(0.0, 255.0) as u8;
            *self.bits.add(i + 3) = 0;
        }
    }

    #[inline]
    fn get(&self, x: i32, y: i32) -> Rgb {
        if x < 0 || y < 0 || x >= self.w || y >= self.h {
            return BLACK;
        }
        let i = ((y * self.w + x) * 4) as usize;
        unsafe {
            Rgb {
                r: *self.bits.add(i + 2) as f32,
                g: *self.bits.add(i + 1) as f32,
                b: *self.bits.add(i) as f32,
            }
        }
    }
}

/// A 32-bit top-down DIB selected into a memory DC; dropping frees it.
struct Dib {
    w: i32,
    h: i32,
    mem: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut c_void,
}

impl Dib {
    fn new(w: i32, h: i32) -> Option<Dib> {
        if w < 1 || h < 1 {
            return None;
        }
        unsafe {
            let mem = CreateCompatibleDC(None);
            if mem.0.is_null() {
                return None;
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    biSizeImage: 0,
                    biXPelsPerMeter: 0,
                    biYPelsPerMeter: 0,
                    biClrUsed: 0,
                    biClrImportant: 0,
                },
                bmiColors: [windows::Win32::Graphics::Gdi::RGBQUAD::default()],
            };
            let mut bits: *mut c_void = null_mut();
            let bmp = match CreateDIBSection(Some(mem), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(b) => b,
                Err(_) => {
                    let _ = DeleteDC(mem);
                    return None;
                }
            };
            let old = SelectObject(mem, HGDIOBJ(bmp.0));
            Some(Dib { w, h, mem, bmp, old, bits })
        }
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            let _ = SelectObject(self.mem, self.old);
            let _ = DeleteObject(HGDIOBJ(self.bmp.0));
            let _ = DeleteDC(self.mem);
        }
    }
}

// ---- The scene and the glass ------------------------------------------------------------------

/// The four colour lights of the scene: centre x (of the width), centre y
/// (of the height) and radius (of the width).
const LIGHTS: [(f32, f32, f32); 4] = [
    (0.175, 0.092, 0.3625),
    (0.825, 0.079, 0.3375),
    (0.875, 0.737, 0.375),
    (0.2125, 0.803, 0.375),
];

/// The scene behind the glass at pixel (x, y) of a `w` × `h` window: a deep
/// wall, four hard colour discs (the kit's wallpaper: colour the clear glass
/// can bend) and a 35% scrim over them that keeps the text readable.
fn scene(x: f32, y: f32, w: f32, h: f32, p: &Palette) -> Rgb {
    let mut c = Rgb::of(p.base);
    for (i, (fx, fy, fr)) in LIGHTS.iter().enumerate() {
        let cx = fx * w;
        let cy = fy * h;
        let rad = fr * w;
        let dx = x - cx;
        let dy = y - cy;
        let d2 = dx * dx + dy * dy;
        let outer = rad + 0.5;
        if d2 >= outer * outer {
            continue;
        }
        let inner = (rad - 0.5).max(0.0);
        let t = if d2 <= inner * inner { 1.0 } else { outer - d2.sqrt() };
        c = c.mix(Rgb::of(p.scene[i]), t);
    }
    c.mix(if p.dark { BLACK } else { WHITE }, 0.35)
}

/// The scene as a frosted card sees it: 1.5 times as vivid, under the
/// frost tint (white at 85% on light, dark grey at 62% on dark).
fn frosted(x: f32, y: f32, w: f32, h: f32, p: &Palette) -> Rgb {
    scene(x, y, w, h, p).saturate(1.5).mix(Rgb::of(p.frost), p.frost_tint)
}

/// Signed distance to a rounded rect (negative inside) and the outward
/// normal of the nearest edge.
fn sd_round(px: f32, py: f32, x: f32, y: f32, w: f32, h: f32, r: f32) -> (f32, f32, f32) {
    let r = r.clamp(0.0, w.min(h) * 0.5);
    let cx = x + w * 0.5;
    let cy = y + h * 0.5;
    let dx = (px - cx).abs() - (w * 0.5 - r);
    let dy = (py - cy).abs() - (h * 0.5 - r);
    let qx = dx.max(0.0);
    let qy = dy.max(0.0);
    let q = (qx * qx + qy * qy).sqrt();
    let d = q + dx.max(dy).min(0.0) - r;
    let sx = if px >= cx { 1.0 } else { -1.0 };
    let sy = if py >= cy { 1.0 } else { -1.0 };
    let (nx, ny) = if q > 0.0 {
        (sx * qx / q, sy * qy / q)
    } else if dx > dy {
        (sx, 0.0)
    } else {
        (0.0, sy)
    };
    (d, nx, ny)
}

/// A soft shadow under a rounded pane: the pane shifted down by `dy`,
/// darkening the scene over `blur` px.
fn shadow_round(px: &mut Pixels, rect: RECT, radius: f32, dy: f32, blur: f32, alpha: f32) {
    let x0 = rect.left as f32;
    let y0 = rect.top as f32 + dy;
    let w = (rect.right - rect.left) as f32;
    let h = (rect.bottom - rect.top) as f32;
    let from_x = ((x0 - blur).floor() as i32).max(0);
    let from_y = ((y0 - blur).floor() as i32).max(0);
    let to_x = ((x0 + w + blur).ceil() as i32).min(px.w);
    let to_y = ((y0 + h + blur).ceil() as i32).min(px.h);
    for y in from_y..to_y {
        for x in from_x..to_x {
            let (d, _, _) = sd_round(x as f32 + 0.5, y as f32 + 0.5, x0, y0, w, h, radius);
            if d >= blur {
                continue;
            }
            let t = 1.0 - (d.max(0.0) / blur);
            let a = alpha * t * t;
            let c = px.get(x, y);
            px.put(x, y, c.mix(BLACK, a));
        }
    }
}

/// Which rim line a frosted pane draws: a card draws the kit's white line
/// inside its rim on dark glass only; the input has a hairline on its edge.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Rim {
    Card,
    Field,
}

/// A frosted pane (a glass card, the input): the scene, pulled towards its
/// centre at the rim and frosted, fading into `flat` inside, where a native
/// EDIT child (which paints that same colour) sits in step with the pane.
/// `band` is where the frost ends, inside the EDIT's inset.
#[allow(clippy::too_many_arguments)]
fn frosted_pane(
    px: &mut Pixels,
    rect: RECT,
    radius: f32,
    band: f32,
    flat: u32,
    rim: Rim,
    win: (i32, i32),
    p: &Palette,
    s: f32,
) {
    let x0 = rect.left as f32;
    let y0 = rect.top as f32;
    let w = (rect.right - rect.left) as f32;
    let h = (rect.bottom - rect.top) as f32;
    let (ww, wh) = (win.0 as f32, win.1 as f32);
    let flat = Rgb::of(flat);
    // The kit's card pulls what is behind it towards its centre by 6.5% of
    // the viewport, fading fast close to the edge.
    let bend = 0.065 * ww.min(wh);
    let from_x = ((x0 - 1.0).floor() as i32).max(0);
    let from_y = ((y0 - 1.0).floor() as i32).max(0);
    let to_x = ((x0 + w + 1.0).ceil() as i32).min(px.w);
    let to_y = ((y0 + h + 1.0).ceil() as i32).min(px.h);
    for y in from_y..to_y {
        for x in from_x..to_x {
            let (d, nx, ny) = sd_round(x as f32 + 0.5, y as f32 + 0.5, x0, y0, w, h, radius);
            if d > 0.5 {
                continue;
            }
            let cov = (0.5 - d).clamp(0.0, 1.0);
            let inside = (-d).max(0.0);
            let t = (1.0 - inside / band).clamp(0.0, 1.0);
            let mut c = flat;
            if t > 0.0 {
                let pull = bend * t.powi(6);
                let fr = frosted(
                    x as f32 + 0.5 + nx * pull,
                    y as f32 + 0.5 + ny * pull,
                    ww,
                    wh,
                    p,
                );
                c = c.mix(fr, t * t);
            }
            if p.dark {
                // Dark glass: a white line at 45%, 0.95 px wide, just inside the rim.
                let a = 0.45 * (1.0 - ((inside - 0.6 * s).abs() / (1.1 * s))).clamp(0.0, 1.0);
                c = c.mix(WHITE, a);
            } else if rim == Rim::Field {
                // Light glass has no line on a card; an input has a dark hairline on its edge.
                let a = 0.10 * (1.0 - (inside / (1.2 * s))).clamp(0.0, 1.0);
                c = c.mix(BLACK, a);
            }
            if cov < 1.0 {
                let bg = scene(x as f32 + 0.5, y as f32 + 0.5, ww, wh, p);
                c = bg.mix(c, cov);
            }
            px.put(x, y, c);
        }
    }
}

/// A clear glass pill (the provider pills, the "First run" badge, the status
/// pill): it bends the scene behind it at its rim, lets it through with a
/// light tint, and adds the rim light and the shadow along the bottom.
fn clear_pill(px: &mut Pixels, rect: RECT, win: (i32, i32), p: &Palette, s: f32) {
    let x0 = rect.left as f32;
    let y0 = rect.top as f32;
    let w = (rect.right - rect.left) as f32;
    let h = (rect.bottom - rect.top) as f32;
    let (ww, wh) = (win.0 as f32, win.1 as f32);
    let tint = if p.dark { 0.12 } else { 0.55 };
    let from_x = ((x0 - 1.0).floor() as i32).max(0);
    let from_y = ((y0 - 1.0).floor() as i32).max(0);
    let to_x = ((x0 + w + 1.0).ceil() as i32).min(px.w);
    let to_y = ((y0 + h + 1.0).ceil() as i32).min(px.h);
    for y in from_y..to_y {
        for x in from_x..to_x {
            let (d, nx, ny) = sd_round(x as f32 + 0.5, y as f32 + 0.5, x0, y0, w, h, h * 0.5);
            if d > 0.5 {
                continue;
            }
            let cov = (0.5 - d).clamp(0.0, 1.0);
            let inside = (-d).max(0.0);
            let k = (1.0 - inside / (h * 0.5)).clamp(0.0, 1.0);
            let shift = 7.0 * s * k * k * k;
            let sc = scene(
                x as f32 + 0.5 + nx * shift,
                y as f32 + 0.5 + ny * shift,
                ww,
                wh,
                p,
            );
            let mut c = sc.mix(WHITE, tint);
            let lip = (1.0 - ((inside - 0.7 * s).abs() / (1.1 * s))).clamp(0.0, 1.0)
                * (-ny).clamp(0.0, 1.0);
            c = c.mix(WHITE, lip * (if p.dark { 0.55 } else { 0.85 }));
            let shade = (1.0 - (inside / (7.0 * s))).clamp(0.0, 1.0) * ny.max(0.0);
            c = c.mix(BLACK, shade * (if p.dark { 0.22 } else { 0.10 }));
            let line = (1.0 - (inside / (1.2 * s))).clamp(0.0, 1.0);
            c = c.mix(if p.dark { WHITE } else { BLACK }, line * (if p.dark { 0.20 } else { 0.10 }));
            if cov < 1.0 {
                let bg = scene(x as f32 + 0.5, y as f32 + 0.5, ww, wh, p);
                c = bg.mix(c, cov);
            }
            px.put(x, y, c);
        }
    }
}

// ---- GDI+ shapes ----------------------------------------------------------------------------

struct Gfx(Gp);

impl Gfx {
    fn new(hdc: HDC) -> Option<Gfx> {
        let mut g: Gp = null_mut();
        if unsafe { GdipCreateFromHDC(hdc.0, &mut g) } != 0 || g.is_null() {
            return None;
        }
        unsafe {
            let _ = GdipSetSmoothingMode(g, 4);
        }
        Some(Gfx(g))
    }

    fn fill(&self, path: Gp, color: u32) {
        unsafe {
            let mut b: Gp = null_mut();
            if GdipCreateSolidFill(color, &mut b) == 0 {
                let _ = GdipFillPath(self.0, b, path);
                let _ = GdipDeleteBrush(b);
            }
        }
    }

    fn stroke(&self, path: Gp, color: u32, width: f32) {
        unsafe {
            let mut pen: Gp = null_mut();
            if GdipCreatePen1(color, width, 0, &mut pen) == 0 {
                let _ = GdipDrawPath(self.0, pen, path);
                let _ = GdipDeletePen(pen);
            }
        }
    }

    fn circle(&self, cx: f32, cy: f32, r: f32, color: u32) {
        unsafe {
            let mut p: Gp = null_mut();
            if GdipCreatePath(0, &mut p) != 0 {
                return;
            }
            GdipAddPathEllipse(p, cx - r, cy - r, 2.0 * r, 2.0 * r);
            self.fill(p, color);
            let _ = GdipDeletePath(p);
        }
    }

    fn ring(&self, cx: f32, cy: f32, r: f32, width: f32, color: u32) {
        unsafe {
            let mut p: Gp = null_mut();
            if GdipCreatePath(0, &mut p) != 0 {
                return;
            }
            GdipAddPathEllipse(p, cx - r, cy - r, 2.0 * r, 2.0 * r);
            self.stroke(p, color, width);
            let _ = GdipDeletePath(p);
        }
    }

    /// The Freefall droplet: orange liquid glass, with a shade at the belly,
    /// a light rim and a specular highlight.
    fn droplet(&self, cx: f32, cy: f32, size: f32, p: &Palette) {
        let r = size * 0.34;
        let belly = cy + size * 0.10;
        let tip = cy - size * 0.52;
        unsafe {
            let mut path: Gp = null_mut();
            if GdipCreatePath(0, &mut path) != 0 {
                return;
            }
            GdipAddPathBezier(
                path,
                cx,
                tip,
                cx + size * 0.09,
                cy - size * 0.22,
                cx + r,
                cy - size * 0.10,
                cx + r,
                belly,
            );
            GdipAddPathArc(path, cx - r, belly - r, 2.0 * r, 2.0 * r, 0.0, 180.0);
            GdipAddPathBezier(
                path,
                cx - r,
                belly,
                cx - r,
                cy - size * 0.10,
                cx - size * 0.09,
                cy - size * 0.22,
                cx,
                tip,
            );
            GdipClosePathFigure(path);
            let top = PointF { x: cx, y: tip };
            let bottom = PointF { x: cx, y: belly + r };
            let mut b: Gp = null_mut();
            if GdipCreateLineBrush(
                &top,
                &bottom,
                argb(p.accent_hi, 1.0),
                argb(p.accent_lo, 1.0),
                0,
                &mut b,
            ) == 0
            {
                let _ = GdipFillPath(self.0, b, path);
                let _ = GdipDeleteBrush(b);
            }
            let mut shade: Gp = null_mut();
            if GdipCreatePath(0, &mut shade) == 0 {
                GdipAddPathEllipse(shade, cx - r * 0.72, belly - r * 0.1, r * 1.44, r * 1.04);
                self.fill(shade, argb(0x000000, 0.10));
                let _ = GdipDeletePath(shade);
            }
            self.stroke(path, argb(0xFFFFFF, 0.42), (1.1 * size / 60.0).max(1.0));
            let _ = GdipDeletePath(path);
        }
        self.circle(cx - r * 0.32, belly - r * 0.34, r * 0.26, argb(0xFFFFFF, 0.55));
        self.circle(cx - r * 0.42, belly - r * 0.46, r * 0.11, argb(0xFFFFFF, 0.8));
    }
}

impl Drop for Gfx {
    fn drop(&mut self) {
        unsafe {
            let _ = GdipDeleteGraphics(self.0);
        }
    }
}

// ---- Animations -----------------------------------------------------------------------------

pub const TIMER_ANIM: usize = 2;
const FRAME_MS: u32 = 16;
const HOVER_SECS: f32 = 0.14;

pub fn ease_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

struct Btn {
    from: f32,
    to: f32,
    at: Instant,
}

impl Btn {
    fn value(&self, now: Instant) -> f32 {
        let t = (now.saturating_duration_since(self.at).as_secs_f32() / HOVER_SECS).clamp(0.0, 1.0);
        self.from + (self.to - self.from) * ease_out(t)
    }

    fn done(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.at).as_secs_f32() >= HOVER_SECS || self.from == self.to
    }
}

struct Surface {
    w: i32,
    h: i32,
    dark: bool,
    /// The status line the surface was painted with (the pill text).
    status: Option<(Phase, String)>,
    dib: Dib,
}

struct UiState {
    started: bool,
    tray: isize,
    timer: bool,
    buttons: HashMap<isize, Btn>,
    surfaces: HashMap<isize, Surface>,
    /// (top-level window, pulse area, active)
    pulse: Option<(isize, RECT, bool)>,
    /// The Ask input shows its placeholder (so it is drawn in the quieter ink).
    placeholder: bool,
}

thread_local! {
    static UI: RefCell<UiState> = RefCell::new(UiState {
        started: false,
        tray: 0,
        timer: false,
        buttons: HashMap::new(),
        surfaces: HashMap::new(),
        pulse: None,
        placeholder: false,
    });
}

pub(crate) fn set_placeholder(on: bool) {
    UI.with(|u| u.borrow_mut().placeholder = on);
}

pub(crate) fn is_placeholder() -> bool {
    UI.with(|u| u.borrow().placeholder)
}

/// Once, before any window paints: GDI+ and Inter.
pub fn start(tray: HWND, exe_dir: &Path) {
    load_fonts(exe_dir);
    let mut token = 0usize;
    let input = StartupInput { version: 1, callback: null_mut(), suppress_bg: 0, suppress_codecs: 0 };
    let status = unsafe { GdiplusStartup(&mut token, &input, null_mut()) };
    UI.with(|u| {
        let mut u = u.borrow_mut();
        u.started = status == 0;
        u.tray = tray.0 as isize;
    });
}

pub fn stop() {
    UI.with(|u| {
        let mut u = u.borrow_mut();
        u.surfaces.clear();
        u.buttons.clear();
        u.timer = false;
        u.started = false;
    });
}

fn ensure_timer(u: &mut UiState) {
    if u.timer || u.tray == 0 {
        return;
    }
    unsafe {
        let _ = SetTimer(Some(HWND(u.tray as *mut c_void)), TIMER_ANIM, FRAME_MS, None);
    }
    u.timer = true;
}

/// The cursor entered or left a button: animate its hover at 60 fps.
pub fn hover(hwnd: HWND, on: bool) {
    UI.with(|u| {
        let mut u = u.borrow_mut();
        let key = hwnd.0 as isize;
        let now = Instant::now();
        let to = if on { 1.0 } else { 0.0 };
        let cur = u.buttons.get(&key).map(|b| b.value(now)).unwrap_or(0.0);
        let same = u.buttons.get(&key).map(|b| b.to == to).unwrap_or(false);
        if same || (cur - to).abs() < 0.001 {
            return;
        }
        u.buttons.insert(key, Btn { from: cur, to, at: now });
        ensure_timer(&mut u);
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    });
}

/// Remember whether the Ask header's working pulse is running; the timer then
/// repaints only that small dot area.
pub fn set_pulse(hwnd: HWND, rect: RECT, active: bool) {
    UI.with(|u| {
        let mut u = u.borrow_mut();
        let changed = match u.pulse {
            Some((h, _, a)) => h != hwnd.0 as isize || a != active,
            None => true,
        };
        if changed {
            u.pulse = Some((hwnd.0 as isize, rect, active));
        }
        if active {
            ensure_timer(&mut u);
        }
    });
}

/// 60 fps tick: advance hover transitions and the pulse, repaint only what
/// changed. Stops the timer when nothing animates.
pub fn tick() {
    UI.with(|u| {
        let mut u = u.borrow_mut();
        let now = Instant::now();
        let mut busy = false;
        let mut repaint: Vec<isize> = Vec::new();
        for (&key, b) in u.buttons.iter() {
            if !b.done(now) {
                busy = true;
                repaint.push(key);
            }
        }
        for key in repaint {
            unsafe {
                let _ = InvalidateRect(Some(HWND(key as *mut c_void)), None, false);
            }
        }
        if let Some((hwnd, rect, active)) = u.pulse {
            if active && hwnd != 0 {
                busy = true;
                unsafe {
                    let _ = InvalidateRect(Some(HWND(hwnd as *mut c_void)), Some(&rect), false);
                }
            }
        }
        if !busy && u.timer {
            if u.tray != 0 {
                unsafe {
                    let _ = KillTimer(Some(HWND(u.tray as *mut c_void)), TIMER_ANIM);
                }
            }
            u.timer = false;
        }
    });
}

fn hover_of(hwnd: HWND) -> f32 {
    UI.with(|u| {
        let u = u.borrow();
        u.buttons
            .get(&(hwnd.0 as isize))
            .map(|b| b.value(Instant::now()))
            .unwrap_or(0.0)
    })
}

pub fn forget(hwnd: HWND) {
    UI.with(|u| {
        let mut u = u.borrow_mut();
        let key = hwnd.0 as isize;
        u.buttons.remove(&key);
        u.buttons
            .retain(|&k, _| !unsafe { IsChild(hwnd, HWND(k as *mut c_void)).as_bool() });
        u.surfaces.remove(&key);
        if let Some((p, _, _)) = u.pulse {
            if p == key {
                u.pulse = None;
            }
        }
    });
}

// ---- Layout ---------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look {
    Primary,
    Glass,
    Ghost,
}

#[derive(Debug, Clone)]
pub struct Layout {
    pub s: f32,
    pub edit: RECT,
    pub input: Option<RECT>,
    pub buttons: Vec<(u32, &'static str, RECT, Look)>,
}

fn scaled(x: f32, y: f32, w: f32, h: f32, s: f32) -> RECT {
    RECT {
        left: (x * s).round() as i32,
        top: (y * s).round() as i32,
        right: ((x + w) * s).round() as i32,
        bottom: ((y + h) * s).round() as i32,
    }
}

fn inset(rect: RECT, by: i32) -> RECT {
    RECT {
        left: rect.left + by,
        top: rect.top + by,
        right: rect.right - by,
        bottom: rect.bottom - by,
    }
}

/// The frosted card of a dialog (logical units, scaled to the window).
fn card_rect(kind: Kind, s: f32) -> Option<RECT> {
    match kind {
        Kind::Onboarding => Some(scaled(40.0, 364.0, 720.0, 312.0, s)),
        Kind::Ask => Some(scaled(40.0, 160.0, 720.0, 364.0, s)),
        Kind::Status => Some(scaled(40.0, 104.0, 720.0, 420.0, s)),
        Kind::Tray => None,
    }
}

/// The frosted input pill of the Ask window (logical units, scaled).
fn input_pill(kind: Kind, s: f32) -> Option<RECT> {
    if kind == Kind::Ask {
        Some(scaled(40.0, 96.0, 600.0, 48.0, s))
    } else {
        None
    }
}

/// The inset of the native EDIT child inside its frosted card: wider than
/// the frost band, so the EDIT sits on the flat part of the pane.
fn card_inset(s: f32) -> i32 {
    (24.0 * s).round() as i32
}

/// The geometry of a dialog in logical units (96 dpi), scaled to the window.
pub(crate) fn layout(kind: Kind, w: i32, _h: i32) -> Layout {
    let s = (w as f32 / 800.0).max(0.5);
    let card = card_rect(kind, s);
    let edit = card.map(|c| inset(c, card_inset(s))).unwrap_or_default();
    match kind {
        Kind::Onboarding => Layout {
            s,
            edit,
            input: None,
            buttons: vec![
                (ONBOARD_QUIT, "Quit", scaled(40.0, 688.0, 88.0, 48.0, s), Look::Ghost),
                (IDOK, "Continue", scaled(468.0, 688.0, 128.0, 48.0, s), Look::Glass),
                (ONBOARD_DEMO, "Try Demo", scaled(604.0, 688.0, 156.0, 48.0, s), Look::Primary),
            ],
        },
        Kind::Ask => Layout {
            s,
            edit,
            input: Some(scaled(136.0, 104.0, 476.0, 32.0, s)),
            buttons: vec![
                (IDCANCEL, "Close", scaled(664.0, 548.0, 96.0, 40.0, s), Look::Glass),
                (IDOK, "Ask", scaled(648.0, 96.0, 112.0, 48.0, s), Look::Primary),
            ],
        },
        Kind::Status => Layout {
            s,
            edit,
            input: None,
            buttons: vec![(IDCANCEL, "Close", scaled(664.0, 548.0, 96.0, 40.0, s), Look::Glass)],
        },
        Kind::Tray => Layout { s, edit: RECT::default(), input: None, buttons: Vec::new() },
    }
}

fn phase_color(phase: Phase, p: &Palette) -> u32 {
    match phase {
        Phase::Onboarding | Phase::Starting | Phase::Running => p.warn,
        Phase::Ready => p.ok,
        Phase::Stopped => p.ink3,
        Phase::Error => p.bad,
    }
}

fn status_line(st: &Status) -> &str {
    if st.line.is_empty() { "Starting" } else { &st.line }
}

fn status_pill(w: i32, s: f32, hdc: HDC, text: &str, px: i32) -> (f32, RECT) {
    let tw = measure(hdc, text, px, 500) as f32;
    let pill_w = tw + 42.0 * s;
    let x = w as f32 - 40.0 * s - pill_w;
    let dot_x = x + 16.0 * s;
    let rect = scaled(x / s, 29.0, pill_w / s, 30.0, s);
    (dot_x, rect)
}

/// The provider pills of the first-run hero (centre x and y in logical
/// units): clear glass over the scene.
fn hero_pills(hdc: HDC, s: f32) -> Vec<(&'static str, RECT)> {
    let pills = [
        ("Local", 400.0, 34.0),
        ("OpenRouter", 168.0, 82.0),
        ("Anthropic", 560.0, 76.0),
        ("OpenAI", 280.0, 142.0),
        ("Gemini", 600.0, 142.0),
    ];
    let px = (13.0 * s) as i32;
    pills
        .into_iter()
        .map(|(name, cx, cy)| {
            let tw = measure(hdc, name, px, 600) as f32 / s;
            let w = tw + 32.0;
            let h = 32.0;
            (name, scaled(cx - w * 0.5, cy - h * 0.5, w, h, s))
        })
        .collect()
}

/// The "First run" glass badge of the first-run wordmark row.
fn first_run_pill(hdc: HDC, s: f32) -> RECT {
    let tw = measure(hdc, "First run", (12.0 * s) as i32, 500) as f32 / s;
    let w = tw + 28.0;
    scaled(760.0 - w, 233.0, w, 26.0, s)
}

/// Paint the static glass of a window into a fresh surface: the scene, the
/// shadows, the frosted panes, the clear pills, the droplets, then the text.
#[allow(clippy::too_many_arguments)]
fn paint_static(
    dib: &Dib,
    kind: Kind,
    w: i32,
    h: i32,
    s: f32,
    p: &Palette,
    status: Option<&Status>,
) {
    let hdc = dib.mem;
    let win = (w, h);
    let (wf, hf) = (w as f32, h as f32);
    let mut px = unsafe { Pixels::new(dib.bits, w, h) };
    for y in 0..h {
        for x in 0..w {
            px.put(x, y, scene(x as f32 + 0.5, y as f32 + 0.5, wf, hf, p));
        }
    }
    let deep = if p.dark { 0.30 } else { 0.12 };
    let far = if p.dark { 0.26 } else { 0.10 };
    match kind {
        Kind::Onboarding => {
            let card = card_rect(kind, s).unwrap_or_default();
            let pills = hero_pills(hdc, s);
            let badge = first_run_pill(hdc, s);
            let l = layout(kind, w, h);
            shadow_round(&mut px, card, 28.0 * s, 8.0 * s, 18.0 * s, deep);
            shadow_round(&mut px, card, 28.0 * s, 18.0 * s, 40.0 * s, far);
            shadow_round(&mut px, badge, 13.0 * s, 2.0 * s, 9.0 * s, deep);
            for (_, r) in &pills {
                shadow_round(&mut px, *r, 16.0 * s, 3.0 * s, 11.0 * s, deep);
            }
            for (_, _, r, look) in &l.buttons {
                if *look != Look::Ghost {
                    let radius = (r.bottom - r.top) as f32 * 0.5;
                    shadow_round(&mut px, *r, radius, 4.0 * s, 14.0 * s, deep);
                    shadow_round(&mut px, *r, radius, 9.0 * s, 28.0 * s, far);
                }
            }
            for (_, r) in &pills {
                clear_pill(&mut px, *r, win, p, s);
            }
            clear_pill(&mut px, badge, win, p, s);
            frosted_pane(&mut px, card, 28.0 * s, 20.0 * s, p.card, Rim::Card, win, p, s);
            if let Some(g) = Gfx::new(hdc) {
                g.droplet(wf * 0.5, 138.0 * s, 60.0 * s, p);
                g.droplet(56.0 * s, 246.0 * s, 24.0 * s, p);
            }
            for (name, r) in &pills {
                draw_text(hdc, name, *r, (13.0 * s) as i32, 600, p.ink, DT_CENTER);
            }
            draw_text(hdc, "First run", badge, (12.0 * s) as i32, 500, p.ink, DT_CENTER);
            draw_text(hdc, "Freefall", scaled(76.0, 232.0, 200.0, 28.0, s), (20.0 * s) as i32, 600, p.ink, 0);
            draw_text(hdc, "What Freefall shares", scaled(40.0, 280.0, 720.0, 42.0, s), (30.0 * s) as i32, 600, p.ink, 0);
            draw_text(hdc, "Nothing leaves your PC until you choose.", scaled(40.0, 326.0, 720.0, 24.0, s), (15.0 * s) as i32, 400, p.ink2, 0);
            draw_text(hdc, "Esc quits · Enter continues", scaled(152.0, 700.0, 300.0, 24.0, s), (12.0 * s) as i32, 400, p.ink3, 0);
        }
        Kind::Ask | Kind::Status => {
            let line = status.map(status_line).unwrap_or("Starting");
            let px_small = (12.5 * s) as i32;
            let (dot_x, pill) = status_pill(w, s, hdc, line, px_small);
            let input = input_pill(kind, s);
            let card = card_rect(kind, s).unwrap_or_default();
            let l = layout(kind, w, h);
            shadow_round(&mut px, card, 28.0 * s, 8.0 * s, 18.0 * s, deep);
            shadow_round(&mut px, card, 28.0 * s, 18.0 * s, 40.0 * s, far);
            shadow_round(&mut px, pill, 15.0 * s, 2.0 * s, 9.0 * s, deep);
            if let Some(r) = input {
                shadow_round(&mut px, r, 24.0 * s, 5.0 * s, 16.0 * s, deep);
                shadow_round(&mut px, r, 24.0 * s, 12.0 * s, 32.0 * s, far);
            }
            for (_, _, r, look) in &l.buttons {
                if *look != Look::Ghost {
                    let radius = (r.bottom - r.top) as f32 * 0.5;
                    shadow_round(&mut px, *r, radius, 4.0 * s, 14.0 * s, deep);
                    shadow_round(&mut px, *r, radius, 9.0 * s, 28.0 * s, far);
                }
            }
            clear_pill(&mut px, pill, win, p, s);
            if let Some(r) = input {
                frosted_pane(&mut px, r, 24.0 * s, 8.0 * s, p.field, Rim::Field, win, p, s);
            }
            frosted_pane(&mut px, card, 28.0 * s, 20.0 * s, p.card, Rim::Card, win, p, s);
            if let Some(g) = Gfx::new(hdc) {
                g.droplet(54.0 * s, 44.0 * s, 34.0 * s, p);
                if let Some(st) = status {
                    g.circle(dot_x, 44.0 * s, 4.0 * s, argb(phase_color(st.phase, p), 1.0));
                }
                if input.is_some() {
                    g.droplet(62.0 * s, 120.0 * s, 22.0 * s, p);
                }
            }
            draw_text(hdc, "Freefall", scaled(76.0, 26.0, 240.0, 36.0, s), (21.0 * s) as i32, 600, p.ink, 0);
            let text_rect = RECT { left: (dot_x + 12.0 * s) as i32, ..pill };
            draw_text(hdc, line, text_rect, px_small, 500, p.ink, 0);
            if input.is_some() {
                draw_text(hdc, "NOW", scaled(82.0, 108.0, 46.0, 24.0, s), (11.0 * s) as i32, 600, p.ink3, 0);
                draw_text(hdc, "Esc closes · Enter asks", scaled(44.0, 556.0, 400.0, 24.0, s), (12.0 * s) as i32, 400, p.ink3, 0);
            } else {
                draw_text(hdc, "Esc closes", scaled(44.0, 556.0, 400.0, 24.0, s), (12.0 * s) as i32, 400, p.ink3, 0);
            }
        }
        Kind::Tray => {}
    }
}

// ---- Window painting ------------------------------------------------------------------------

/// Paint a dialog: the cached static glass, then only what animates.
pub(crate) fn paint(hwnd: HWND, kind: Kind, status: Option<&Status>) {
    use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT};
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        if hdc.0.is_null() {
            return;
        }
        let p = palette();
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
        let l = layout(kind, w, h);
        let s = l.s;
        let line = status.map(|st| (st.phase, status_line(st).to_string()));
        let stale = UI.with(|u| {
            let u = u.borrow();
            match u.surfaces.get(&(hwnd.0 as isize)) {
                Some(sf) => sf.w != w || sf.h != h || sf.dark != p.dark || sf.status != line,
                None => true,
            }
        });
        let mut fresh = false;
        if stale {
            let started = UI.with(|u| u.borrow().started);
            if started {
                if let Some(dib) = Dib::new(w, h) {
                    paint_static(&dib, kind, w, h, s, &p, status);
                    UI.with(|u| {
                        let mut u = u.borrow_mut();
                        u.surfaces.insert(
                            hwnd.0 as isize,
                            Surface { w, h, dark: p.dark, status: line, dib },
                        );
                    });
                    fresh = true;
                }
            }
        }
        let blit = UI.with(|u| {
            let u = u.borrow();
            u.surfaces.get(&(hwnd.0 as isize)).map(|sf| sf.dib.mem)
        });
        if let Some(mem) = blit {
            if fresh {
                let _ = BitBlt(hdc, 0, 0, w, h, Some(mem), 0, 0, SRCCOPY);
            } else {
                let x = ps.rcPaint.left.max(0);
                let y = ps.rcPaint.top.max(0);
                let cw = (ps.rcPaint.right - x).min(w - x);
                let ch = (ps.rcPaint.bottom - y).min(h - y);
                if cw > 0 && ch > 0 {
                    let _ = BitBlt(hdc, x, y, cw, ch, Some(mem), x, y, SRCCOPY);
                }
            }
        }
        // The working pulse: only this small dot area repaints at 60 fps.
        if kind == Kind::Ask {
            if let Some(st) = status {
                let active = matches!(st.phase, Phase::Starting | Phase::Running);
                let line = status_line(st);
                let px = (12.5 * s) as i32;
                let (dot_x, _) = status_pill(w, s, hdc, line, px);
                let cy = 44.0 * s;
                let r = 14.0 * s;
                let rect = RECT {
                    left: (dot_x - r) as i32,
                    top: (cy - r) as i32,
                    right: (dot_x + r) as i32,
                    bottom: (cy + r) as i32,
                };
                set_pulse(hwnd, rect, active);
                if active {
                    let t = (Instant::now().duration_since(zero()).as_millis() % 1400) as f32 / 1400.0;
                    let wave = (t * std::f32::consts::TAU).sin() * 0.5 + 0.5;
                    let color = phase_color(st.phase, &p);
                    if let Some(g) = Gfx::new(hdc) {
                        g.ring(dot_x, cy, (5.0 + wave * 6.5) * s, 1.3 * s, argb(color, 0.55 * (1.0 - wave)));
                    }
                }
            }
        }
        let _ = EndPaint(hwnd, &ps);
    }
}

fn zero() -> Instant {
    static ZERO: OnceLock<Instant> = OnceLock::new();
    *ZERO.get_or_init(Instant::now)
}

// ---- Owner-drawn buttons --------------------------------------------------------------------

const ODS_SELECTED: u32 = 1;
const ODS_DISABLED: u32 = 4;
const ODS_FOCUS: u32 = 0x10;
/// The kit's focus ring (`#3291FF`).
const FOCUS_RING: u32 = 0x3291FF;

/// One glass button drawn per pixel over the scene: clear glass bends the
/// scene behind it and tints it (white at 60% on light, 10% on dark), tinted
/// glass takes the accent colour and adds light and shadow, and a ghost
/// button is its label alone. Hover brightens and swells the pill, a press
/// sinks it, and focus draws the kit's blue ring.
#[allow(clippy::too_many_arguments)]
fn button_glass(
    px: &mut Pixels,
    at: (f32, f32),
    w: f32,
    h: f32,
    look: Look,
    hover: f32,
    pressed: bool,
    disabled: bool,
    focused: bool,
    win: (i32, i32),
    p: &Palette,
    s: f32,
) {
    let (ax, ay) = at;
    let (ww, wh) = (win.0 as f32, win.1 as f32);
    // The pill sits 2 px inside its rect at rest and swells out on hover.
    let grow = ((2.0 - 1.5 * hover) * s).max(0.0);
    let x0 = ax + grow;
    let y0 = ay + grow;
    let pw = w - grow * 2.0;
    let ph = h - grow * 2.0;
    let radius = ph * 0.5;
    for ly in 0..px.h {
        for lx in 0..px.w {
            let gx = ax + lx as f32 + 0.5;
            let gy = ay + ly as f32 + 0.5;
            // What lies under the button: the scene and any nearby shadow
            // (copied from the cached pane), so the animation leaves no box.
            let bg = px.get(lx, ly);
            let (d, nx, ny) = sd_round(gx, gy, x0, y0, pw, ph, radius);
            if d > 0.5 {
                px.put(lx, ly, bg);
                continue;
            }
            let cov = (0.5 - d).clamp(0.0, 1.0);
            let inside = (-d).max(0.0);
            let mut c = match look {
                Look::Ghost => {
                    let a = (if p.dark { 0.09 } else { 0.08 }) * hover
                        + if pressed { 0.05 } else { 0.0 };
                    bg.mix(if p.dark { WHITE } else { BLACK }, a.min(0.2))
                }
                Look::Glass => {
                    let k = (1.0 - inside / (ph * 0.5)).clamp(0.0, 1.0);
                    let shift = 7.0 * s * k * k * k;
                    let sc = scene(gx + nx * shift, gy + ny * shift, ww, wh, p);
                    let tint = if p.dark { 0.10 + 0.05 * hover } else { 0.60 + 0.05 * hover };
                    let mut g = sc.mix(WHITE, tint);
                    if pressed {
                        g = g.mix(BLACK, if p.dark { 0.10 } else { 0.06 });
                    }
                    let lip = (1.0 - ((inside - 0.75 * s).abs() / (1.15 * s))).clamp(0.0, 1.0)
                        * (-ny).clamp(0.0, 1.0);
                    g = g.mix(WHITE, lip * (if p.dark { 0.50 } else { 0.80 }));
                    let ex = (gx - (x0 + pw * 0.5)) / (pw * 0.42);
                    let ey = (gy - (y0 + ph * 0.20)) / (ph * 0.30);
                    let sp = (1.0 - (ex * ex + ey * ey)).clamp(0.0, 1.0);
                    g = g.mix(WHITE, sp * sp * (if p.dark { 0.10 } else { 0.16 }) * (1.0 + 0.6 * hover));
                    let shade = (1.0 - (inside / (8.0 * s))).clamp(0.0, 1.0) * ny.max(0.0);
                    g = g.mix(BLACK, shade * (if p.dark { 0.28 } else { 0.12 }));
                    let line = (1.0 - (inside / (1.2 * s))).clamp(0.0, 1.0);
                    g = g.mix(if p.dark { WHITE } else { BLACK }, line * (if p.dark { 0.16 } else { 0.10 }));
                    g
                }
                Look::Primary => {
                    let top = Rgb::of(p.accent_hi);
                    let bottom = Rgb::of(p.accent_lo);
                    let u = ((gy - y0) / ph).clamp(0.0, 1.0);
                    let u = if pressed { (u + 0.35).min(1.0) } else { u };
                    let mut g = top.mix(bottom, u);
                    if hover > 0.0 && !pressed {
                        g = g.mix(WHITE, 0.07 * hover);
                    }
                    let ex = (gx - (x0 + pw * 0.5)) / (pw * 0.40);
                    let ey = (gy - (y0 + ph * 0.16)) / (ph * 0.34);
                    let sp = (1.0 - (ex * ex + ey * ey)).clamp(0.0, 1.0);
                    g = g.mix(WHITE, sp * sp * (0.18 + 0.10 * hover));
                    let lip = (1.0 - ((inside - 0.75 * s).abs() / (1.15 * s))).clamp(0.0, 1.0)
                        * (-ny).clamp(0.0, 1.0);
                    g = g.mix(WHITE, lip * 0.45);
                    let shade = (1.0 - (inside / (10.0 * s))).clamp(0.0, 1.0) * ny.max(0.0);
                    g = g.mix(BLACK, shade * 0.24);
                    // Tinted glass keeps a little of the scene behind it.
                    g.mix(bg, 0.05)
                }
            };
            if focused {
                let ring = (1.0 - ((inside - 3.0 * s).abs() / (1.0 * s))).clamp(0.0, 1.0);
                c = c.mix(Rgb::of(FOCUS_RING), ring);
            }
            if disabled {
                c = bg.mix(c, 0.4);
            }
            if cov < 1.0 {
                c = bg.mix(c, cov);
            }
            px.put(lx, ly, c);
        }
    }
}

fn look_of(kind: Kind, caption: &str) -> Look {
    match kind {
        Kind::Onboarding => match caption {
            "Try Demo" => Look::Primary,
            "Quit" => Look::Ghost,
            _ => Look::Glass,
        },
        Kind::Ask => match caption {
            "Ask" => Look::Primary,
            _ => Look::Glass,
        },
        _ => Look::Glass,
    }
}

/// WM_DRAWITEM for one of the dialog's buttons: the scene and the glass
/// pill behind the button are painted into a small DIB, blitted to the
/// item's DC, and the caption is drawn over them.
pub(crate) fn draw_button(dialog: HWND, kind: Kind, dis: &DRAWITEMSTRUCT) {
    let hwnd = dis.hwndItem;
    let hdc = dis.hDC;
    let p = palette();
    let rc = dis.rcItem;
    let (w, h) = ((rc.right - rc.left) as f32, (rc.bottom - rc.top) as f32);
    if w < 1.0 || h < 1.0 {
        return;
    }
    let mut wr = RECT::default();
    let _ = unsafe { GetClientRect(dialog, &mut wr) };
    let s = ((wr.right as f32) / 800.0).max(0.5);
    let hover = hover_of(hwnd);
    let pressed = (dis.itemState.0 & ODS_SELECTED) != 0;
    let disabled = (dis.itemState.0 & ODS_DISABLED) != 0;
    let focused = (dis.itemState.0 & ODS_FOCUS) != 0;
    let caption = caption_of(hwnd);
    let look = look_of(kind, &caption);
    // Where the button sits in the dialog's client area, whichever
    // coordinates the item's DC uses on this Windows build.
    let mut br = RECT::default();
    let _ = unsafe { GetWindowRect(hwnd, &mut br) };
    let mut at = POINT { x: br.left, y: br.top };
    let _ = unsafe { ScreenToClient(dialog, &mut at) };
    let Some(dib) = Dib::new(w as i32, h as i32) else { return };
    let mut px = unsafe { Pixels::new(dib.bits, dib.w, dib.h) };
    // Start from the cached pane under the button (the scene and any shadow
    // of a neighbouring card or pill), so the glass corners and the hover
    // animation never cut a rectangle out of the background.
    let cached = UI.with(|u| u.borrow().surfaces.get(&(dialog.0 as isize)).map(|sf| sf.dib.mem));
    if let Some(mem) = cached {
        unsafe {
            let _ = BitBlt(dib.mem, 0, 0, dib.w, dib.h, Some(mem), at.x, at.y, SRCCOPY);
        }
    } else {
        let (ww, wh) = (wr.right as f32, wr.bottom as f32);
        for ly in 0..dib.h {
            for lx in 0..dib.w {
                let gx = at.x as f32 + lx as f32 + 0.5;
                let gy = at.y as f32 + ly as f32 + 0.5;
                let c = scene(gx, gy, ww, wh, &p);
                px.put(lx, ly, c);
            }
        }
    }
    button_glass(
        &mut px,
        (at.x as f32, at.y as f32),
        w,
        h,
        look,
        hover,
        pressed,
        disabled,
        focused,
        (wr.right, wr.bottom),
        &p,
        s,
    );
    unsafe {
        let _ = BitBlt(hdc, rc.left, rc.top, dib.w, dib.h, Some(dib.mem), 0, 0, SRCCOPY);
    }
    let px_font = if h / s >= 46.0 { (15.0 * s) as i32 } else { (14.0 * s) as i32 };
    let ink = match look {
        Look::Primary => 0xFFFFFF,
        Look::Glass => p.ink,
        Look::Ghost => lerp(p.ink2, p.ink, hover),
    };
    let ink = if disabled {
        lerp(ink, if p.dark { 0x20243A } else { 0xE6E8EF }, 0.55)
    } else {
        ink
    };
    draw_text(hdc, &caption, rc, px_font, 600, ink, DT_CENTER);
}

fn caption_of(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn easing_is_monotonic_and_settles() {
        assert_eq!(ease_out(0.0), 0.0);
        assert_eq!(ease_out(1.0), 1.0);
        let mut last = 0.0;
        for i in 0..=20 {
            let v = ease_out(i as f32 / 20.0);
            assert!(v >= last, "ease went backwards at {i}");
            last = v;
        }
    }

    #[test]
    fn the_layout_keeps_every_control_inside_and_apart() {
        let hit = |a: RECT, b: RECT| {
            a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
        };
        for (kind, w, h) in [(Kind::Onboarding, 800, 760), (Kind::Ask, 800, 620), (Kind::Status, 800, 620)] {
            let l = layout(kind, w, h);
            let inside = |r: RECT| {
                r.left >= 0 && r.top >= 0 && r.right <= w && r.bottom <= h && r.right > r.left && r.bottom > r.top
            };
            assert!(inside(l.edit), "{kind:?} edit");
            if let Some(i) = l.input {
                assert!(inside(i), "{kind:?} input");
                assert!(!hit(l.edit, i), "{kind:?} input covers the edit");
            }
            for (id, text, r, _) in &l.buttons {
                assert!(inside(*r), "{kind:?} button {text} ({id})");
                assert!(!hit(l.edit, *r), "{kind:?} button {text} covers the edit");
                if let Some(i) = l.input {
                    assert!(!hit(i, *r), "{kind:?} button {text} covers the input");
                }
            }
        }
    }

    #[test]
    fn the_rounded_distance_measures_the_glass_edge() {
        let (d, _, _) = sd_round(50.0, 24.0, 0.0, 0.0, 100.0, 48.0, 24.0);
        assert!((d + 24.0).abs() < 0.01, "middle of the pill: {d}");
        let (d, _, ny) = sd_round(50.0, 47.0, 0.0, 0.0, 100.0, 48.0, 24.0);
        assert!(d < 0.0 && d > -2.0, "near the bottom edge: {d}");
        assert!(ny > 0.9, "the normal points out of the bottom: {ny}");
        let (d, _, _) = sd_round(50.0, -2.0, 0.0, 0.0, 100.0, 48.0, 24.0);
        assert!(d > 0.0, "outside the pill: {d}");
    }
}
