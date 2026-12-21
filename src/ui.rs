//! Shared drawing helpers for the island pages.
//!
//! All page layouts are written in "dp relative to the expanded pill's top-left"
//! (the pill is 240x64 dp when open). `Ctx` converts that to canvas pixels, applies the
//! fade-in, and skips nothing by itself: pages call `fits()` to avoid drawing a row
//! while the pill is still too short to contain it.

use tiny_skia::{
    FillRule, FilterQuality, IntSize, LineCap, Paint, Path, PathBuilder, Pattern, Pixmap, Rect, SpreadMode, Stroke,
    StrokeDash, Transform,
};

use crate::draw::rounded_rect;
use crate::text::{Style, TextRenderer};

/// Expanded pill size in dp. Every page is laid out inside this.
pub const PILL_W: f32 = 300.0;
pub const PILL_H: f32 = 88.0;
/// Top bar height in dp. The island is centered in it (see `island::TOP_MARGIN`).
pub const BAR_H: f32 = 32.0;

pub const ACCENT: [u8; 3] = [217, 119, 87];

/// Decode a PNG into a premultiplied pixmap.
pub fn decode_png(bytes: &[u8]) -> Option<Pixmap> {
    let img = image::load_from_memory(bytes).ok()?.to_rgba8();
    let (w, h) = (img.width(), img.height());
    let mut data = img.into_raw();
    for px in data.chunks_exact_mut(4) {
        let a = px[3] as u32;
        for c in &mut px[..3] {
            *c = (*c as u32 * a / 255) as u8;
        }
    }
    Pixmap::from_vec(data, IntSize::from_wh(w, h)?)
}

/// Something the mouse can be over.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Hit {
    /// Page tab on the right edge.
    Tab(usize),
    /// Media: 0 = previous, 1 = play/pause, 2 = next.
    Media(usize),
    /// Timer preset chips: 5m, 10m, 25m, +1m.
    Chip(usize),
    TimerPlay,
    TimerReset,
    /// The AI page launch button.
    Claude,
    /// The AI page settings (gear) button.
    AiGear,
}

pub struct Ctx<'a> {
    pub pm: &'a mut Pixmap,
    pub text: Option<&'a mut TextRenderer>,
    pub logo: Option<&'a Pixmap>,
    /// Pill left/top in canvas pixels, current size, DPI scale and fade (0..1).
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub s: f32,
    pub fade: f32,
    /// Font weight/number style for the next text calls.
    pub style: Style,
}

impl Ctx<'_> {
    pub fn set_style(&mut self, bold: bool, tabular: bool) {
        self.style = Style { bold, tabular };
    }

    /// Has the pill grown tall enough to contain something at `ly` dp from its top?
    pub fn fits(&self, ly: f32) -> bool {
        ly * self.s <= self.h
    }

    /// dp (relative to pill) -> canvas pixels.
    pub fn pt(&self, lx: f32, ly: f32) -> (f32, f32) {
        (self.x + lx * self.s, self.y + ly * self.s)
    }

    fn paint(&self, rgba: [u8; 4]) -> Paint<'static> {
        let mut p = Paint::default();
        p.set_color_rgba8(rgba[0], rgba[1], rgba[2], (rgba[3] as f32 * self.fade).min(255.0) as u8);
        p.anti_alias = true;
        p
    }

    pub fn fill(&mut self, path: &Path, rgba: [u8; 4]) {
        let p = self.paint(rgba);
        self.pm.fill_path(path, &p, FillRule::Winding, Transform::identity(), None);
    }

    pub fn rrect(&mut self, lx: f32, ly: f32, w: f32, h: f32, r: f32, rgba: [u8; 4]) {
        let (x, y) = self.pt(lx, ly);
        if let Some(path) = rounded_rect(x, y, w * self.s, h * self.s, r * self.s) {
            self.fill(&path, rgba);
        }
    }

    pub fn stroke(&mut self, path: &Path, width_dp: f32, rgba: [u8; 4], dashed: bool) {
        let p = self.paint(rgba);
        let mut st = Stroke { width: width_dp * self.s, line_cap: LineCap::Round, ..Default::default() };
        if dashed {
            st.dash = StrokeDash::new(vec![4.0 * self.s, 4.0 * self.s], 0.0);
        }
        self.pm.stroke_path(path, &p, &st, Transform::identity(), None);
    }

    pub fn text(&mut self, t: &str, lx: f32, base: f32, size: f32, rgb: [u8; 3], alpha: f32, max_w: f32) {
        let (x, y) = self.pt(lx, base);
        let (s, fade, st) = (self.s, self.fade, self.style);
        if let Some(tr) = self.text.as_deref_mut() {
            tr.draw(self.pm, t, x, y, size * s, rgb, alpha * fade, max_w * s, st);
        }
    }

    /// The Claude starburst, `size` dp square with its top-left at (lx, ly). `alpha` 0..1.
    pub fn logo(&mut self, lx: f32, ly: f32, size: f32, alpha: f32) {
        let Some(img) = self.logo else { return };
        self.image(img, lx, ly, size, alpha);
    }

    /// Any image, `size` dp square with its top-left at (lx, ly).
    pub fn image(&mut self, img: &Pixmap, lx: f32, ly: f32, size: f32, alpha: f32) {
        let (x, y) = self.pt(lx, ly);
        let side = size * self.s;
        let k = side / img.width() as f32;
        let Some(rect) = Rect::from_xywh(x, y, side, side) else { return };
        let mut p = Paint::default();
        p.anti_alias = true;
        p.shader = Pattern::new(
            img.as_ref(),
            SpreadMode::Pad,
            FilterQuality::Bicubic,
            alpha * self.fade,
            Transform::from_translate(x, y).pre_scale(k, k),
        );
        self.pm.fill_rect(rect, &p, Transform::identity(), None);
    }

    pub fn text_width(&mut self, t: &str, size: f32) -> f32 {
        let (s, st) = (self.s, self.style);
        self.text.as_deref_mut().map_or(0.0, |tr| tr.width(t, size * s, st) / s)
    }

    /// Text centered horizontally on `cx` dp.
    pub fn text_c(&mut self, t: &str, cx: f32, base: f32, size: f32, rgb: [u8; 3], alpha: f32) {
        let w = self.text_width(t, size);
        self.text(t, cx - w / 2.0, base, size, rgb, alpha, 400.0);
    }
}

// ---- icons (canvas pixels, `s` = DPI scale) ----

pub fn play_icon(cx: f32, cy: f32, s: f32) -> Option<Path> {
    let mut pb = PathBuilder::new();
    pb.move_to(cx - 4.0 * s, cy - 6.0 * s);
    pb.line_to(cx - 4.0 * s, cy + 6.0 * s);
    pb.line_to(cx + 6.0 * s, cy);
    pb.close();
    pb.finish()
}

pub fn pause_icon(cx: f32, cy: f32, s: f32) -> Option<Path> {
    let mut pb = PathBuilder::new();
    pb.push_rect(Rect::from_xywh(cx - 5.0 * s, cy - 6.0 * s, 3.5 * s, 12.0 * s)?);
    pb.push_rect(Rect::from_xywh(cx + 1.5 * s, cy - 6.0 * s, 3.5 * s, 12.0 * s)?);
    pb.finish()
}

/// Triangle plus a bar. `back` mirrors it for "previous".
pub fn skip_icon(cx: f32, cy: f32, s: f32, back: bool) -> Option<Path> {
    let d = if back { -1.0 } else { 1.0 };
    let mut pb = PathBuilder::new();
    pb.move_to(cx - 6.0 * d * s, cy - 5.5 * s);
    pb.line_to(cx - 6.0 * d * s, cy + 5.5 * s);
    pb.line_to(cx + 3.0 * d * s, cy);
    pb.close();
    let bar_x = if back { cx - 6.5 * s } else { cx + 4.0 * s };
    pb.push_rect(Rect::from_xywh(bar_x, cy - 5.5 * s, 2.5 * s, 11.0 * s)?);
    pb.finish()
}

/// A circular arc as a polyline. Angles in radians, 0 = 3 o'clock, `start` = -PI/2 is 12 o'clock.
pub fn arc_path(cx: f32, cy: f32, r: f32, start: f32, sweep: f32) -> Option<Path> {
    let steps = ((sweep.abs() / (std::f32::consts::TAU / 48.0)).ceil() as usize).max(2);
    let mut pb = PathBuilder::new();
    for i in 0..=steps {
        let a = start + sweep * i as f32 / steps as f32;
        let (px, py) = (cx + r * a.cos(), cy + r * a.sin());
        if i == 0 {
            pb.move_to(px, py);
        } else {
            pb.line_to(px, py);
        }
    }
    pb.finish()
}

// ---- page tabs (right edge) ----

/// The tab column starts here (dp). Page content stays left of `NAV_X - 8`.
pub const NAV_X: f32 = PILL_W - 32.0;
const TABS: usize = 4;
const TAB_TOP: f32 = 6.0;
const TAB_STEP: f32 = (PILL_H - 2.0 * TAB_TOP) / TABS as f32;

/// Each tab owns a full-height slice of the right edge (32 x 19 dp), so it is easy to hit.
pub fn nav_hit(lx: f32, ly: f32) -> Option<usize> {
    if lx >= NAV_X && (0.0..PILL_H).contains(&ly) {
        Some((((ly - TAB_TOP) / TAB_STEP).floor().max(0.0) as usize).min(TABS - 1))
    } else {
        None
    }
}

pub fn draw_nav(c: &mut Ctx, page: usize, hover: Option<Hit>) {
    if !c.fits(PILL_H - 2.0) {
        return;
    }
    for i in 0..TABS {
        let top = TAB_TOP + TAB_STEP * i as f32;
        let active = i == page;
        let hot = hover == Some(Hit::Tab(i));
        let bg = if active { 42 } else if hot { 22 } else { 0 };
        if bg > 0 {
            c.rrect(NAV_X + 3.0, top + 1.0, 22.0, TAB_STEP - 2.0, 7.0, [255, 255, 255, bg]);
        }
        let a = if active { 255 } else if hot { 205 } else { 125 };
        let (cx, cy) = c.pt(NAV_X + 14.0, top + TAB_STEP / 2.0);
        let s = c.s;
        match i {
            // Media: play triangle.
            0 => {
                if let Some(p) = play_icon(cx, cy, s * 0.7) {
                    c.fill(&p, [255, 255, 255, a]);
                }
            }
            // Timer: clock face.
            1 => {
                if let Some(p) = arc_path(cx, cy, 5.2 * s, 0.0, std::f32::consts::TAU) {
                    c.stroke(&p, 1.5, [255, 255, 255, a], false);
                }
                let mut pb = PathBuilder::new();
                pb.move_to(cx, cy - 3.4 * s);
                pb.line_to(cx, cy);
                pb.line_to(cx + 2.7 * s, cy + 1.6 * s);
                if let Some(p) = pb.finish() {
                    c.stroke(&p, 1.4, [255, 255, 255, a], false);
                }
            }
            // Resources: little bar chart.
            2 => {
                for (k, hgt) in [4.0f32, 8.0, 6.0, 10.0].iter().enumerate() {
                    let bx = cx - 6.0 * s + k as f32 * 4.0 * s;
                    let mut pb = PathBuilder::new();
                    pb.move_to(bx, cy + 5.0 * s);
                    pb.line_to(bx, cy + 5.0 * s - hgt * s);
                    if let Some(p) = pb.finish() {
                        c.stroke(&p, 2.0, [255, 255, 255, a], false);
                    }
                }
            }
            // Claude: the real starburst.
            _ => c.logo(NAV_X + 14.0 - 8.0, top + TAB_STEP / 2.0 - 8.0, 16.0, if active { 1.0 } else if hot { 0.85 } else { 0.55 }),
        }
    }
}

/// One connected display.
#[derive(Clone, Copy)]
pub struct Mon {
    /// The HMONITOR, as a number (stable while the display stays connected).
    pub h: isize,
    /// Full area of the display, in virtual-screen pixels.
    pub rect: windows::Win32::Foundation::RECT,
    pub primary: bool,
    /// DPI scale of this display (1.0 = 96 dpi).
    pub scale: f32,
}

/// DPI scale of one monitor.
fn scale_of(mon: windows::Win32::Graphics::Gdi::HMONITOR) -> f32 {
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    let (mut x, mut y) = (0u32, 0u32);
    unsafe {
        if GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut x, &mut y).is_ok() && x > 0 {
            return x as f32 / 96.0;
        }
        windows::Win32::UI::HiDpi::GetDpiForSystem() as f32 / 96.0
    }
}

/// Every connected display, the primary one first.
pub fn monitors() -> Vec<Mon> {
    use windows::Win32::Foundation::{BOOL, LPARAM, RECT, TRUE};
    use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO};
    unsafe extern "system" fn cb(h: HMONITOR, _dc: HDC, _r: *mut RECT, lp: LPARAM) -> BOOL {
        let out = &mut *(lp.0 as *mut Vec<Mon>);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(h, &mut mi).as_bool() {
            out.push(Mon { h: h.0 as isize, rect: mi.rcMonitor, primary: mi.dwFlags & 1 != 0, scale: scale_of(h) });
        }
        TRUE
    }
    let mut v: Vec<Mon> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut v as *mut _ as isize));
    }
    v.sort_by_key(|m| !m.primary);
    v
}

/// DPI scale of the primary monitor *right now*. `GetDpiForSystem` is frozen at launch, so it
/// goes stale when a monitor is plugged in or out.
pub fn dpi_scale() -> f32 {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTOPRIMARY};
    unsafe { scale_of(MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY)) }
}

/// The display a window is mostly on.
pub fn monitor_of_window(hwnd: windows::Win32::Foundation::HWND) -> Option<Mon> {
    use windows::Win32::Graphics::Gdi::{MonitorFromWindow, MONITOR_DEFAULTTONEAREST};
    let h = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) }.0 as isize;
    monitors().into_iter().find(|m| m.h == h)
}
