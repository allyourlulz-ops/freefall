//! The Freefall look: Inter, a dark/light Liquid Glass surface, GDI+ shapes and
//! GDI text. The static glass of a window is painted once into a cached 32-bit
//! DIB; a repaint only blits the invalid part, so 60 fps hover transitions and
//! the working pulse never repaint the whole window.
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
use windows::Win32::Foundation::{COLORREF, HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    AddFontResourceExW, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BitBlt, CreateCompatibleDC,
    CreateDIBSection, CreateFontW, CreateSolidBrush, DIB_RGB_COLORS, DRAW_TEXT_FORMAT, DeleteDC,
    DeleteObject, DrawTextW, FONT_CHARSET, FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION,
    FONT_QUALITY, FR_PRIVATE, GetDC, GetTextFaceW, HBRUSH, HBITMAP, HDC, HFONT, HGDIOBJ,
    InvalidateRect, ReleaseDC, SRCCOPY, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::UI::Controls::DRAWITEMSTRUCT;
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetWindowTextW, IsChild, KillTimer, SetTimer,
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
    fn GdipAddPathLine(path: Gp, x1: f32, y1: f32, x2: f32, y2: f32) -> i32;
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
    fn GdipFillRectangle(graphics: Gp, brush: Gp, x: f32, y: f32, w: f32, h: f32) -> i32;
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
    pub bg_top: u32,
    pub bg_bot: u32,
    pub ink: u32,
    pub ink2: u32,
    pub ink3: u32,
    pub accent: u32,
    pub accent_hi: u32,
    pub accent_lo: u32,
    pub ok: u32,
    pub warn: u32,
    pub bad: u32,
    pub card: u32,
    pub field: u32,
    pub line: u32,
    pub sky: [u32; 4],
}

const LIGHT: Palette = Palette {
    dark: false,
    bg_top: 0xF4F6FA,
    bg_bot: 0xE6E9F0,
    ink: 0x15171C,
    ink2: 0x50555F,
    ink3: 0x878C98,
    accent: 0xFF6233,
    accent_hi: 0xFF8F61,
    accent_lo: 0xE34A1C,
    ok: 0x1FA971,
    warn: 0xF2A600,
    bad: 0xE3365A,
    card: 0xFFFFFF,
    field: 0xFFFFFF,
    line: 0xD8DBE2,
    sky: [0xA9C6F2, 0xD3DCEF, 0xF8D9C2, 0xF6BE9E],
};

const DARK: Palette = Palette {
    dark: true,
    bg_top: 0x20242F,
    bg_bot: 0x12141A,
    ink: 0xF3F4F7,
    ink2: 0xB4B9C4,
    ink3: 0x767C8A,
    accent: 0xFF6233,
    accent_hi: 0xFF9C73,
    accent_lo: 0xF0582B,
    ok: 0x38C98B,
    warn: 0xFFBB2E,
    bad: 0xFF5577,
    card: 0x1A1D25,
    field: 0x242833,
    line: 0x3A3F4C,
    sky: [0x121A33, 0x1E2747, 0x3B2E4A, 0x5A3542],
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
/// (bundled or installed) or Segoe UI.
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
    let _ = FACE.set(
        ["Inter", "Segoe UI"]
            .into_iter()
            .find(|n| face_available(n))
            .unwrap_or("Segoe UI")
            .to_string(),
    );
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
        let w = wide(face());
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

    fn fill_rect(&self, x: f32, y: f32, w: f32, h: f32, color: u32) {
        unsafe {
            let mut b: Gp = null_mut();
            if GdipCreateSolidFill(color, &mut b) != 0 {
                return;
            }
            let _ = GdipFillRectangle(self.0, b, x, y, w, h);
            let _ = GdipDeleteBrush(b);
        }
    }

    fn fill_rect_grad(&self, x: f32, y: f32, w: f32, h: f32, top: u32, bottom: u32) {
        let Some(b) = self.line_brush(x + w * 0.5, y, x + w * 0.5, y + h, top, bottom) else {
            return;
        };
        unsafe {
            let _ = GdipFillRectangle(self.0, b, x, y, w, h);
            let _ = GdipDeleteBrush(b);
        }
    }

    fn line_brush(&self, x1: f32, y1: f32, x2: f32, y2: f32, c1: u32, c2: u32) -> Option<Gp> {
        let p1 = PointF { x: x1, y: y1 };
        let p2 = PointF { x: x2, y: y2 };
        let mut b: Gp = null_mut();
        // WrapModeTile extends the gradient along the line; every caller spans
        // it exactly over the rect it fills.
        let s = unsafe { GdipCreateLineBrush(&p1, &p2, c1, c2, 0, &mut b) };
        if s == 0 && !b.is_null() { Some(b) } else { None }
    }

    fn round_path(&self, x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<Gp> {
        unsafe {
            let mut p: Gp = null_mut();
            if GdipCreatePath(0, &mut p) != 0 {
                return None;
            }
            let r = r.min(w * 0.5).min(h * 0.5).max(0.0);
            if r <= 0.5 {
                GdipAddPathLine(p, x, y, x + w, y);
                GdipAddPathLine(p, x + w, y, x + w, y + h);
                GdipAddPathLine(p, x + w, y + h, x, y + h);
                GdipClosePathFigure(p);
                return Some(p);
            }
            let (x2, y2) = (x + w, y + h);
            GdipAddPathArc(p, x, y, 2.0 * r, 2.0 * r, 180.0, 90.0);
            GdipAddPathLine(p, x + r, y, x2 - r, y);
            GdipAddPathArc(p, x2 - 2.0 * r, y, 2.0 * r, 2.0 * r, 270.0, 90.0);
            GdipAddPathLine(p, x2, y + r, x2, y2 - r);
            GdipAddPathArc(p, x2 - 2.0 * r, y2 - 2.0 * r, 2.0 * r, 2.0 * r, 0.0, 90.0);
            GdipAddPathLine(p, x2 - r, y2, x + r, y2);
            GdipAddPathArc(p, x, y2 - 2.0 * r, 2.0 * r, 2.0 * r, 90.0, 90.0);
            GdipClosePathFigure(p);
            Some(p)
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

    fn fill(&self, path: Gp, color: u32) {
        unsafe {
            let mut b: Gp = null_mut();
            if GdipCreateSolidFill(color, &mut b) == 0 {
                let _ = GdipFillPath(self.0, b, path);
                let _ = GdipDeleteBrush(b);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn round(&self, x: f32, y: f32, w: f32, h: f32, r: f32, fill: Option<u32>, line: Option<(u32, f32)>) {
        let Some(path) = self.round_path(x, y, w, h, r) else { return };
        if let Some(c) = fill {
            self.fill(path, c);
        }
        if let Some((c, width)) = line {
            self.stroke(path, c, width);
        }
        unsafe {
            let _ = GdipDeletePath(path);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn round_grad(
        &self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        top: u32,
        bottom: u32,
        line: Option<(u32, f32)>,
    ) {
        let Some(path) = self.round_path(x, y, w, h, r) else { return };
        if let Some(b) = self.line_brush(x + w * 0.5, y, x + w * 0.5, y + h, top, bottom) {
            unsafe {
                let _ = GdipFillPath(self.0, b, path);
                let _ = GdipDeleteBrush(b);
            }
        }
        if let Some((c, width)) = line {
            self.stroke(path, c, width);
        }
        unsafe {
            let _ = GdipDeletePath(path);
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

    /// A soft light behind the header: stacked translucent circles.
    fn glow(&self, cx: f32, cy: f32, radius: f32, color: u32, strength: f32) {
        let steps = 10;
        for i in (1..=steps).rev() {
            let t = i as f32 / steps as f32;
            self.circle(cx, cy, radius * t, argb(color, strength * (1.0 - t) * 0.9 + strength * 0.12));
        }
    }

    /// The Freefall droplet: orange liquid glass with a small highlight.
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
            if let Some(b) = self.line_brush(
                cx,
                tip,
                cx,
                belly + r,
                argb(p.accent_hi, 1.0),
                argb(p.accent_lo, 1.0),
            ) {
                let _ = GdipFillPath(self.0, b, path);
                let _ = GdipDeleteBrush(b);
            }
            let _ = GdipDeletePath(path);
        }
        self.circle(cx - r * 0.34, belly - r * 0.30, r * 0.24, argb(0xFFFFFF, 0.42));
    }

    /// A frosted card. Its solid fill matches the Edit child inside it; a top
    /// highlight and a hairline give the glass edge.
    #[allow(clippy::too_many_arguments)]
    fn card(&self, x: f32, y: f32, w: f32, h: f32, r: f32, fill: u32, p: &Palette) {
        let Some(path) = self.round_path(x, y, w, h, r) else { return };
        self.fill(path, fill);
        let line = argb(if p.dark { 0xFFFFFF } else { 0x101318 }, if p.dark { 0.16 } else { 0.10 });
        self.stroke(path, line, 1.0);
        unsafe {
            let _ = GdipDeletePath(path);
            // A light inner edge along the top: the glass highlight.
            let mut top: Gp = null_mut();
            if GdipCreatePath(0, &mut top) == 0 {
                GdipAddPathLine(top, x + r, y + 1.0, x + w - r, y + 1.0);
                self.stroke(top, argb(0xFFFFFF, if p.dark { 0.22 } else { 0.85 }), 1.0);
                let _ = GdipDeletePath(top);
            }
        }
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
    mem: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            let _ = SelectObject(self.mem, self.old);
            let _ = DeleteObject(HGDIOBJ(self.bmp.0));
            let _ = DeleteDC(self.mem);
        }
    }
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

/// The geometry of a dialog in logical units (96 dpi), scaled to the window.
pub(crate) fn layout(kind: Kind, w: i32, _h: i32) -> Layout {
    let s = (w as f32 / 800.0).max(0.5);
    match kind {
        Kind::Onboarding => Layout {
            s,
            edit: scaled(56.0, 376.0, 688.0, 268.0, s),
            input: None,
            buttons: vec![
                (ONBOARD_QUIT, "Quit", scaled(40.0, 690.0, 88.0, 42.0, s), Look::Ghost),
                (IDOK, "Continue", scaled(480.0, 690.0, 120.0, 42.0, s), Look::Glass),
                (ONBOARD_DEMO, "Try Demo", scaled(612.0, 690.0, 148.0, 42.0, s), Look::Primary),
            ],
        },
        Kind::Ask => Layout {
            s,
            edit: scaled(56.0, 214.0, 688.0, 302.0, s),
            input: Some(scaled(92.0, 110.0, 544.0, 32.0, s)),
            buttons: vec![
                (IDCANCEL, "Close", scaled(664.0, 548.0, 96.0, 40.0, s), Look::Glass),
                (IDOK, "Ask", scaled(652.0, 104.0, 96.0, 44.0, s), Look::Primary),
            ],
        },
        Kind::Status => Layout {
            s,
            edit: scaled(56.0, 118.0, 688.0, 392.0, s),
            input: None,
            buttons: vec![(IDCANCEL, "Close", scaled(664.0, 548.0, 96.0, 40.0, s), Look::Glass)],
        },
        Kind::Tray => Layout { s, edit: RECT::default(), input: None, buttons: Vec::new() },
    }
}

fn body_top(kind: Kind, s: f32) -> f32 {
    if kind == Kind::Onboarding { 210.0 * s } else { 0.0 }
}

fn bg_at(kind: Kind, s: f32, h: f32, y: f32, p: &Palette) -> u32 {
    let top = body_top(kind, s);
    let t = ((y - top) / (h - top).max(1.0)).clamp(0.0, 1.0);
    lerp(argb(p.bg_top, 1.0), argb(p.bg_bot, 1.0), t)
}

fn phase_color(phase: Phase, p: &Palette) -> u32 {
    match phase {
        Phase::Onboarding | Phase::Starting | Phase::Running => p.warn,
        Phase::Ready => p.ok,
        Phase::Stopped => p.ink3,
        Phase::Error => p.bad,
    }
}

fn status_pill(w: i32, s: f32, hdc: HDC, text: &str, px: i32) -> (f32, RECT) {
    let tw = measure(hdc, text, px, 500) as f32;
    let pill_w = tw + 42.0 * s;
    let x = w as f32 - 40.0 * s - pill_w;
    let dot_x = x + 16.0 * s;
    let rect = scaled(x / s, 30.0, pill_w / s, 28.0, s);
    (dot_x, rect)
}

/// Paint the static background into a fresh surface.
fn paint_static(hdc: HDC, kind: Kind, w: i32, h: i32, s: f32, p: &Palette, status: Option<&Status>) {
    let Some(g) = Gfx::new(hdc) else { return };
    let (wf, hf) = (w as f32, h as f32);
    g.fill_rect(0.0, 0.0, wf, hf, argb(p.bg_bot, 1.0));
    match kind {
        Kind::Onboarding => {
            let hb = 210.0 * s;
            g.fill_rect_grad(0.0, 0.0, wf, hb * 0.45, argb(p.sky[0], 1.0), argb(p.sky[1], 1.0));
            g.fill_rect_grad(0.0, hb * 0.45, wf, hb * 0.35, argb(p.sky[1], 1.0), argb(p.sky[2], 1.0));
            g.fill_rect_grad(0.0, hb * 0.80, wf, hb * 0.20, argb(p.sky[2], 1.0), argb(p.sky[3], 1.0));
            g.fill_rect_grad(0.0, hb, wf, hf - hb, argb(p.bg_top, 1.0), argb(p.bg_bot, 1.0));
            g.droplet(wf * 0.5, 142.0 * s, 62.0 * s, p);
            hero_pills(&g, hdc, s, p);
            g.droplet(56.0 * s, 250.0 * s, 23.0 * s, p);
            draw_text(hdc, "Freefall", scaled(76.0, 236.0, 200.0, 28.0, s), (20.0 * s) as i32, 600, p.ink, 0);
            let pw = measure(hdc, "First run", (12.0 * s) as i32, 500) as f32 + 26.0 * s;
            let pr = scaled(760.0 - pw / s, 238.0, pw / s, 26.0, s);
            g.round(
                pr.left as f32,
                pr.top as f32,
                (pr.right - pr.left) as f32,
                (pr.bottom - pr.top) as f32,
                13.0 * s,
                Some(argb(0xFFFFFF, if p.dark { 0.08 } else { 0.7 })),
                Some((argb(if p.dark { 0xFFFFFF } else { 0x101318 }, if p.dark { 0.14 } else { 0.10 }), 1.0)),
            );
            draw_text(hdc, "First run", pr, (12.0 * s) as i32, 500, p.ink, DT_CENTER);
            draw_text(hdc, "What Freefall shares", scaled(40.0, 286.0, 720.0, 42.0, s), (30.0 * s) as i32, 600, p.ink, 0);
            draw_text(hdc, "Nothing leaves your PC until you choose.", scaled(40.0, 334.0, 720.0, 24.0, s), (15.0 * s) as i32, 400, p.ink2, 0);
            g.card(40.0 * s, 360.0 * s, 720.0 * s, 300.0 * s, 16.0 * s, argb(p.card, 1.0), p);
            draw_text(hdc, "Esc quits · Enter continues", scaled(152.0, 704.0, 400.0, 24.0, s), (12.0 * s) as i32, 400, p.ink3, 0);
        }
        Kind::Ask | Kind::Status => {
            g.fill_rect_grad(0.0, 0.0, wf, hf, argb(p.bg_top, 1.0), argb(p.bg_bot, 1.0));
            g.glow(80.0 * s, 20.0 * s, 320.0 * s, p.accent, if p.dark { 0.028 } else { 0.032 });
            g.droplet(56.0 * s, 46.0 * s, 32.0 * s, p);
            draw_text(hdc, "Freefall", scaled(78.0, 30.0, 240.0, 32.0, s), (21.0 * s) as i32, 600, p.ink, 0);
            if let Some(st) = status {
                let line = if st.line.is_empty() { "Starting".to_string() } else { st.line.clone() };
                let px = (12.5 * s) as i32;
                let (dot_x, pr) = status_pill(w, s, hdc, &line, px);
                g.round(
                    pr.left as f32,
                    pr.top as f32,
                    (pr.right - pr.left) as f32,
                    (pr.bottom - pr.top) as f32,
                    14.0 * s,
                    Some(argb(0xFFFFFF, if p.dark { 0.07 } else { 0.72 })),
                    Some((argb(if p.dark { 0xFFFFFF } else { 0x101318 }, if p.dark { 0.12 } else { 0.10 }), 1.0)),
                );
                g.circle(dot_x, 44.0 * s, 4.0 * s, argb(phase_color(st.phase, p), 1.0));
                let text_rect = RECT { left: (dot_x + 12.0 * s) as i32, ..pr };
                draw_text(hdc, &line, text_rect, px, 500, p.ink, 0);
            }
            if kind == Kind::Ask {
                g.card(40.0 * s, 96.0 * s, 720.0 * s, 60.0 * s, 18.0 * s, argb(p.field, 1.0), p);
                g.droplet(70.0 * s, 126.0 * s, 20.0 * s, p);
                draw_text(hdc, "NOW", scaled(44.0, 176.0, 300.0, 20.0, s), (11.0 * s) as i32, 600, p.ink3, 0);
                g.card(40.0 * s, 200.0 * s, 720.0 * s, 330.0 * s, 16.0 * s, argb(p.card, 1.0), p);
                draw_text(hdc, "Esc closes · Enter asks", scaled(44.0, 566.0, 400.0, 24.0, s), (12.0 * s) as i32, 400, p.ink3, 0);
            } else {
                g.card(40.0 * s, 104.0 * s, 720.0 * s, 420.0 * s, 16.0 * s, argb(p.card, 1.0), p);
                draw_text(hdc, "Esc closes", scaled(44.0, 566.0, 400.0, 24.0, s), (12.0 * s) as i32, 400, p.ink3, 0);
            }
        }
        Kind::Tray => {}
    }
}

fn hero_pills(g: &Gfx, hdc: HDC, s: f32, p: &Palette) {
    let ink = if p.dark { 0xF3F4F7 } else { 0x15171C };
    // Center x and y of each provider pill (logical): the first-run sky art.
    let pills = [
        ("Local", 400.0, 34.0),
        ("OpenRouter", 168.0, 82.0),
        ("Anthropic", 560.0, 76.0),
        ("OpenAI", 280.0, 142.0),
        ("Gemini", 600.0, 142.0),
    ];
    let px = (13.0 * s) as i32;
    for (name, cx, cy) in pills {
        let tw = measure(hdc, name, px, 600) as f32;
        let w = tw + 30.0 * s;
        let h = 30.0 * s;
        let x = cx * s - w * 0.5;
        let y = cy * s - h * 0.5;
        g.round(
            x,
            y,
            w,
            h,
            h * 0.5,
            Some(argb(0xFFFFFF, if p.dark { 0.13 } else { 0.58 })),
            Some((argb(0xFFFFFF, if p.dark { 0.10 } else { 0.5 }), 1.0)),
        );
        draw_text(
            hdc,
            name,
            RECT { left: x as i32, top: y as i32, right: (x + w) as i32, bottom: (y + h) as i32 },
            px,
            600,
            ink,
            DT_CENTER,
        );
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
        let need = UI.with(|u| {
            let u = u.borrow();
            let key = hwnd.0 as isize;
            let stale = match u.surfaces.get(&key) {
                Some(sf) => sf.w != w || sf.h != h || sf.dark != p.dark,
                None => true,
            };
            if !stale {
                return None;
            }
            if !u.started {
                return Some(None);
            }
            let mem = CreateCompatibleDC(None);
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
                    return Some(None);
                }
            };
            let old = SelectObject(mem, HGDIOBJ(bmp.0));
            Some(Some((mem, bmp, old)))
        });
        if let Some(Some((mem, bmp, old))) = need {
            paint_static(mem, kind, w, h, s, &p, status);
            UI.with(|u| {
                let mut u = u.borrow_mut();
                u.surfaces.insert(hwnd.0 as isize, Surface { w, h, dark: p.dark, mem, bmp, old });
            });
        }
        let blit = UI.with(|u| {
            let u = u.borrow();
            u.surfaces.get(&(hwnd.0 as isize)).map(|sf| sf.mem)
        });
        if let Some(mem) = blit {
            let x = ps.rcPaint.left.max(0);
            let y = ps.rcPaint.top.max(0);
            let cw = (ps.rcPaint.right - x).min(w - x);
            let ch = (ps.rcPaint.bottom - y).min(h - y);
            if cw > 0 && ch > 0 {
                let _ = BitBlt(hdc, x, y, cw, ch, Some(mem), x, y, SRCCOPY);
            }
        }
        // The working pulse: only this small dot area repaints at 60 fps.
        if kind == Kind::Ask {
            if let Some(st) = status {
                let active = matches!(st.phase, Phase::Starting | Phase::Running);
                let line = if st.line.is_empty() { "Starting".to_string() } else { st.line.clone() };
                let px = (12.5 * s) as i32;
                let (dot_x, _) = status_pill(w, s, hdc, &line, px);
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

/// WM_DRAWITEM for one of the dialog's buttons. The glass behind the button is
/// redrawn first (the window's own gradient), so a hover animation never
/// shows a rectangle around the rounded pill.
pub(crate) fn draw_button(dialog: HWND, kind: Kind, dis: &DRAWITEMSTRUCT) {
    let hwnd = dis.hwndItem;
    let hdc = dis.hDC;
    let p = palette();
    let rc = dis.rcItem;
    let (x, y) = (rc.left as f32, rc.top as f32);
    let (w, h) = ((rc.right - rc.left) as f32, (rc.bottom - rc.top) as f32);
    let mut wr = RECT::default();
    let _ = unsafe { GetClientRect(dialog, &mut wr) };
    let s = ((wr.right as f32) / 800.0).max(0.5);
    let hover = hover_of(hwnd);
    let pressed = (dis.itemState.0 & ODS_SELECTED) != 0;
    let disabled = (dis.itemState.0 & ODS_DISABLED) != 0;
    let focused = (dis.itemState.0 & ODS_FOCUS) != 0;
    let caption = caption_of(hwnd);
    let look = match kind {
        Kind::Onboarding => match caption.as_str() {
            "Try Demo" => Look::Primary,
            "Quit" => Look::Ghost,
            _ => Look::Glass,
        },
        Kind::Ask => match caption.as_str() {
            "Ask" => Look::Primary,
            _ => Look::Glass,
        },
        _ => Look::Glass,
    };
    let alpha = if disabled { 0.45 } else { 1.0 };
    let radius = 12.0 * s;
    let Some(g) = Gfx::new(hdc) else { return };
    // Erase the button rect with the dialog's gradient behind it.
    let bg1 = bg_at(kind, s, wr.bottom as f32, y, &p);
    let bg2 = bg_at(kind, s, wr.bottom as f32, y + h, &p);
    g.fill_rect_grad(x, y, w, h, bg1, bg2);
    let px = ((h / s / 3.1).clamp(12.0, 15.0) * s) as i32;
    match look {
        Look::Primary => {
            let hi = if p.dark { lerp(p.accent_hi, 0xFFFFFF, 0.08 * hover) } else { p.accent_hi };
            let lo = if p.dark { lerp(p.accent_lo, 0x000000, 0.08 * hover) } else { p.accent_lo };
            let top = argb(hi, alpha);
            let bottom = argb(if pressed { lerp(hi, lo, 0.55) } else { lo }, alpha);
            g.round(x, y + 1.5 * s, w, h, radius, Some(argb(0x000000, 0.18 * alpha)), None);
            g.round_grad(x, y, w, h, radius, top, bottom, Some((argb(0xFFFFFF, 0.28 * alpha), 1.0 * s)));
            if hover > 0.01 && !pressed {
                g.round(
                    x + 1.5 * s,
                    y + 1.5 * s,
                    w - 3.0 * s,
                    h - 3.0 * s,
                    radius - 1.5 * s,
                    Some(argb(0xFFFFFF, 0.08 * hover * alpha)),
                    None,
                );
            }
            if pressed {
                g.round(
                    x + 1.5 * s,
                    y + 1.5 * s,
                    w - 3.0 * s,
                    h - 3.0 * s,
                    radius - 1.5 * s,
                    Some(argb(0x000000, 0.10 * alpha)),
                    None,
                );
            }
            draw_text(hdc, &caption, rc, px, 600, argb(0xFFFFFF, alpha), DT_CENTER);
        }
        Look::Glass => {
            let fill = if p.dark {
                argb(0xFFFFFF, (0.08 + 0.06 * hover) * alpha)
            } else {
                argb(0xFFFFFF, 0.88 * alpha)
            };
            let line = argb(
                if p.dark { 0xFFFFFF } else { 0x101318 },
                (if p.dark { 0.16 } else { 0.12 }) * alpha,
            );
            g.round(x, y + 1.0 * s, w, h, radius, Some(argb(0x000000, if p.dark { 0.20 } else { 0.06 } * alpha)), None);
            g.round(x, y, w, h, radius, Some(fill), Some((line, 1.0 * s)));
            if pressed {
                g.round(
                    x + 1.0 * s,
                    y + 1.0 * s,
                    w - 2.0 * s,
                    h - 2.0 * s,
                    radius - 1.0 * s,
                    Some(argb(0x000000, 0.10 * alpha)),
                    None,
                );
            }
            draw_text(hdc, &caption, rc, px, 600, argb(p.ink, alpha), DT_CENTER);
        }
        Look::Ghost => {
            if hover > 0.01 {
                g.round(x, y, w, h, radius, Some(argb(if p.dark { 0xFFFFFF } else { 0x000000 }, 0.08 * hover * alpha)), None);
            }
            if pressed {
                g.round(x, y, w, h, radius, Some(argb(0x000000, 0.08 * alpha)), None);
            }
            draw_text(hdc, &caption, rc, px, 500, argb(p.ink2, alpha), DT_CENTER);
        }
    }
    if focused && !disabled {
        let inset = 2.5 * s;
        g.round(
            x + inset,
            y + inset,
            w - inset * 2.0,
            h - inset * 2.0,
            radius - inset,
            None,
            Some((argb(p.accent_hi, 0.9), 1.6 * s)),
        );
    }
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
}
