//! Quick-settings panel: a glass card under the top bar with Bluetooth, volume and brightness.
//!
//! It only exists on screen while you use it: opened from the bar icons, closed when you
//! click anywhere else or press Esc. While hidden it costs nothing (no timers, no polling).
//! Values are read when it opens; drags apply live.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use windows::core::{w, Result};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::canvas::Canvas;
use crate::controls::{self, Bt};
use crate::draw::rounded_rect;
use crate::icons;
use crate::text::TextRenderer;
use crate::ui::{Ctx, BAR_H};

// Layout (dp). The window is the body plus a margin that holds the soft shadow.
const M: f32 = 14.0;
const BODY_W: f32 = 272.0;
const BODY_H: f32 = 208.0;
const TX: f32 = 12.0;
const TW: f32 = 248.0;
const TH: f32 = 56.0;
const SX0: f32 = TX + 56.0;
const SX1: f32 = TX + TW - 52.0;
const BLUE: [u8; 4] = [10, 132, 255, 255];

fn ty(i: usize) -> f32 {
    12.0 + i as f32 * 64.0
}

#[derive(Clone, Copy, PartialEq)]
enum Hit {
    Bluetooth,
    Mute,
    Volume,
    Brightness,
}

struct Panel {
    hwnd: HWND,
    bar: isize,
    scale: f32,
    /// Right edge and top of the bar it opens under (px).
    anchor: (i32, i32),
    canvas: Canvas,
    text: Option<Rc<RefCell<TextRenderer>>>,
    visible: bool,
    vol: Option<(f32, bool)>,
    bri: Option<f32>,
    hover: Option<Hit>,
    drag: Option<Hit>,
    last_bri_set: Instant,
}

thread_local! {
    static PANEL: RefCell<Option<Panel>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Panel) -> R) -> Option<R> {
    PANEL.with(|p| p.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

/// Create the (hidden) panel window. `bar` receives Bluetooth updates.
pub fn init(bar: HWND) -> Result<()> {
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        let class = w!("MyWindowsPanel");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        RegisterClassW(&wc);

        let scale = crate::ui::dpi_scale();
        let (cw, ch) = (((BODY_W + 2.0 * M) * scale).round() as i32, ((BODY_H + 2.0 * M) * scale).round() as i32);
        // Activatable (no NOACTIVATE) so it can notice when you click away.
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            class,
            w!("HalfMac panel"),
            WS_POPUP,
            0,
            0,
            cw,
            ch,
            None,
            None,
            hinst,
            None,
        )?;
        crate::glass::exclude_from_capture(hwnd);
        let canvas = Canvas::new(hwnd, cw, ch)?;
        PANEL.with(|p| {
            *p.borrow_mut() = Some(Panel {
                hwnd,
                bar: bar.0 as isize,
                scale,
                anchor: (0, 0),
                canvas,
                text: crate::text::shared(),
                visible: false,
                vol: None,
                bri: None,
                hover: None,
                drag: None,
                last_bri_set: Instant::now(),
            });
        });
    }
    Ok(())
}

pub fn is_visible() -> bool {
    with(|p| p.visible).unwrap_or(false)
}

pub fn hide() {
    if let Some(h) = with(|p| {
        p.visible = false;
        p.drag = None;
        p.hwnd
    }) {
        unsafe {
            let _ = ShowWindow(h, SW_HIDE);
        }
    }
}

/// Open or close the panel under the bar whose right edge / top / scale are given.
pub fn toggle(right: i32, top: i32, scale: f32) {
    if is_visible() {
        hide();
    } else {
        show(right, top, scale);
    }
}

pub fn show(right: i32, top: i32, scale: f32) {
    let Some(h) = with(|p| {
        p.anchor = (right, top);
        p.scale = scale;
        p.prepare()
    }) else { return };
    unsafe {
        let _ = ShowWindow(h, SW_SHOW);
        let _ = SetForegroundWindow(h);
    }
}

/// Bluetooth answered (or the system changed it): redraw if we're open.
pub fn on_controls() {
    with(|p| {
        if p.visible {
            p.render();
        }
    });
}

impl Panel {
    /// Place, snapshot the background, draw. Returns the window to show.
    fn prepare(&mut self) -> HWND {
        let s = self.scale;
        unsafe {
            let (cw, ch) = (((BODY_W + 2.0 * M) * s).round() as i32, ((BODY_H + 2.0 * M) * s).round() as i32);
            if (cw, ch) != (self.canvas.w, self.canvas.h) {
                let _ = self.canvas.resize(cw, ch);
                let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, 0, 0, cw, ch, SWP_NOMOVE | SWP_NOACTIVATE | SWP_NOREDRAW);
            }
            let x = self.anchor.0 - ((8.0 + M + BODY_W) * s).round() as i32;
            let y = self.anchor.1 + ((BAR_H + 4.0 - M) * s).round() as i32;
            let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, x, y, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOREDRAW);
        }
        self.vol = controls::volume();
        self.bri = controls::brightness();
        controls::bt_refresh(self.bar);
        self.visible = true;
        self.hover = None;
        self.drag = None;
        self.render();
        self.hwnd
    }

    fn hit(&self, px: i32, py: i32) -> Option<Hit> {
        let (lx, ly) = (px as f32 / self.scale - M, py as f32 / self.scale - M);
        let within = |y0: usize| ly >= ty(y0) && ly <= ty(y0) + TH;
        if lx < TX || lx > TX + TW {
            return None;
        }
        if within(0) {
            return Some(Hit::Bluetooth);
        }
        for (i, h) in [(1, Hit::Volume), (2, Hit::Brightness)] {
            if within(i) {
                if lx < TX + 50.0 {
                    return (h == Hit::Volume).then_some(Hit::Mute);
                }
                if h == Hit::Brightness && self.bri.is_none() {
                    return None;
                }
                if lx >= SX0 - 8.0 && lx <= SX1 + 10.0 && ly >= ty(i) + 22.0 {
                    return Some(h);
                }
                // Anywhere else on the tile (title, percent) still counts for the mouse wheel.
                return Some(h);
            }
        }
        None
    }

    fn fraction(&self, px: i32) -> f32 {
        ((px as f32 / self.scale - M - SX0) / (SX1 - SX0)).clamp(0.0, 1.0)
    }

    fn apply(&mut self, which: Hit, f: f32, final_: bool) {
        match which {
            Hit::Volume => {
                self.vol = Some((f, false));
                controls::set_volume(f);
            }
            Hit::Brightness => {
                self.bri = Some(f);
                // Changing brightness is slow-ish: not more than ~20 times a second while dragging.
                if final_ || self.last_bri_set.elapsed() > Duration::from_millis(50) {
                    controls::set_brightness(f);
                    self.last_bri_set = Instant::now();
                }
            }
            _ => {}
        }
        self.render();
    }

    fn render(&mut self) {
        let Some(mut pm) = self.canvas.take() else { return };
        let s = self.scale;
        let (wpx, hpx) = (self.canvas.w as f32, self.canvas.h as f32);
        let mut guard = self.text.as_ref().map(|t| t.borrow_mut());
        let mut c = Ctx {
            pm: &mut pm,
            text: guard.as_deref_mut(),
            logo: None,
            x: M * s,
            y: M * s,
            w: wpx,
            h: hpx,
            s,
            fade: 1.0,
            style: Default::default(),
        };

        // Soft shadow, then the glass body.
        for i in 0..8 {
            let g = (8 - i) as f32 * 1.3;
            c.rrect(-g, 4.0 - g, BODY_W + 2.0 * g, BODY_H + 2.0 * g, 24.0 + g, [0, 0, 0, 7]);
        }
        let (bx, by) = c.pt(0.0, 0.0);
        if let Some(path) = rounded_rect(bx, by, BODY_W * s, BODY_H * s, 24.0 * s) {
            // The shadow was painted under the body too, which is the dark tint: cut it out.
            let mut clear = tiny_skia::Paint::default();
            clear.blend_mode = tiny_skia::BlendMode::Clear;
            clear.anti_alias = true;
            c.pm.fill_path(&path, &clear, tiny_skia::FillRule::Winding, tiny_skia::Transform::identity(), None);
            // No tint and no captured background: truly see-through, with only a faint sheen.
            let tint = [28, 30, 40, 110]; // smoky glass: see-through, but white text stays readable on white
            crate::glass::fill_glass(c.pm, &path, (bx, by, BODY_W * s, BODY_H * s), None, tint, 70, true, s);
            // Soft specular glow in the top-left corner, like light catching curved glass.
            let (cx, cy) = (bx + 46.0 * s, by + 18.0 * s);
            if let Some(sh) = tiny_skia::RadialGradient::new(
                tiny_skia::Point::from_xy(cx, cy),
                tiny_skia::Point::from_xy(cx, cy),
                150.0 * s,
                vec![
                    tiny_skia::GradientStop::new(0.0, tiny_skia::Color::from_rgba8(255, 255, 255, 40)),
                    tiny_skia::GradientStop::new(1.0, tiny_skia::Color::from_rgba8(255, 255, 255, 0)),
                ],
                tiny_skia::SpreadMode::Pad,
                tiny_skia::Transform::identity(),
            ) {
                let mut gp = tiny_skia::Paint::default();
                gp.anti_alias = true;
                gp.shader = sh;
                c.pm.fill_path(&path, &gp, tiny_skia::FillRule::Winding, tiny_skia::Transform::identity(), None);
            }
        }

        let none = |v: [u8; 4]| v;
        // A soft dark copy under icons and text keeps them readable on any background.
        let shade = |v: [u8; 4]| [0, 0, 0, (v[3] as f32 * 0.55) as u8];

        // ---- tile 0: Bluetooth ----
        let bt = controls::bt();
        let on = bt == Bt::On;
        self.tile(&mut c, 0);
        let (icx, icy) = (TX + 10.0 + 18.0, ty(0) + TH / 2.0);
        c.rrect(icx - 18.0, icy - 18.0, 36.0, 36.0, 18.0, if on { BLUE } else { [255, 255, 255, 34] });
        icons::bluetooth(&mut c, icx, icy + 0.9, on, &shade);
        icons::bluetooth(&mut c, icx, icy, on, &none);
        c.set_style(true, false);
        stext(&mut c, "Bluetooth", TX + 56.0, ty(0) + 24.0, 13.0, 1.0, 120.0);
        c.set_style(false, false);
        let sub = match bt {
            Bt::On => "On",
            Bt::Off => "Off",
            Bt::Missing => "Not available",
            Bt::Unknown => "...",
        };
        stext(&mut c, sub, TX + 56.0, ty(0) + 41.0, 11.5, 0.8, 120.0);
        if bt != Bt::Missing {
            let (sx, sy) = (TX + TW - 14.0 - 42.0, ty(0) + TH / 2.0 - 13.0);
            c.rrect(sx, sy, 42.0, 26.0, 13.0, if on { BLUE } else { [255, 255, 255, 50] });
            let kx = if on { sx + 42.0 - 24.0 } else { sx + 2.0 };
            c.rrect(kx + 0.3, sy + 2.9, 22.0, 22.0, 11.0, [0, 0, 0, 40]);
            c.rrect(kx, sy + 2.0, 22.0, 22.0, 11.0, [255, 255, 255, 255]);
        }

        // ---- tile 1: Volume ----
        self.tile(&mut c, 1);
        let (v, muted) = self.vol.unwrap_or((0.0, false));
        let (icx, icy) = (TX + 10.0 + 18.0, ty(1) + TH / 2.0);
        c.rrect(icx - 18.0, icy - 18.0, 36.0, 36.0, 18.0, [255, 255, 255, if self.hover == Some(Hit::Mute) { 52 } else { 34 }]);
        icons::speaker(&mut c, icx, icy + 0.9, v, muted || v <= 0.0, &shade);
        icons::speaker(&mut c, icx, icy, v, muted || v <= 0.0, &none);
        self.slider(&mut c, 1, "Volume", if muted { 0.0 } else { v }, true);

        // ---- tile 2: Brightness ----
        self.tile(&mut c, 2);
        let (icx, icy) = (TX + 10.0 + 18.0, ty(2) + TH / 2.0);
        c.rrect(icx - 18.0, icy - 18.0, 36.0, 36.0, 18.0, [255, 255, 255, 34]);
        icons::sun(&mut c, icx, icy + 0.9, &shade);
        icons::sun(&mut c, icx, icy, &none);
        self.slider(&mut c, 2, "Brightness", self.bri.unwrap_or(0.0), self.bri.is_some());

        drop(guard);
        self.canvas.present(pm);
    }

    /// A lighter glass tile with a hairline edge.
    fn tile(&self, c: &mut Ctx, i: usize) {
        c.rrect(TX, ty(i), TW, TH, 17.0, [255, 255, 255, 22]);
        let (x, y) = c.pt(TX + 0.5, ty(i) + 0.5);
        let s = c.s;
        if let Some(p) = rounded_rect(x, y, (TW - 1.0) * s, (TH - 1.0) * s, 16.5 * s) {
            c.stroke(&p, 1.0, [255, 255, 255, 34], false);
        }
    }

    fn slider(&self, c: &mut Ctx, i: usize, title: &str, frac: f32, enabled: bool) {
        let a = if enabled { 1.0 } else { 0.4 };
        c.set_style(true, false);
        stext(c, title, TX + 56.0, ty(i) + 22.0, 13.0, a, 120.0);
        c.set_style(false, false);
        let label = if enabled { format!("{}%", (frac * 100.0).round() as i32) } else { "n/a".to_string() };
        let tw = c.text_width(&label, 12.0);
        stext(c, &label, TX + TW - 14.0 - tw, ty(i) + 22.0, 12.0, 0.85 * a, tw + 8.0);

        let cy = ty(i) + 40.0;
        let len = SX1 + 8.0 - SX0;
        c.rrect(SX0, cy - 4.0, len, 8.0, 4.0, [255, 255, 255, if enabled { 46 } else { 24 }]);
        if enabled {
            let fw = (len * frac).max(8.0);
            c.rrect(SX0, cy - 4.0, fw, 8.0, 4.0, [255, 255, 255, 235]);
        }
    }
}

fn xy(lp: LPARAM) -> (i32, i32) {
    (lp.0 as i16 as i32, (lp.0 >> 16) as i16 as i32)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_LBUTTONDOWN => {
            let (mx, my) = xy(lp);
            let grabbed = with(|p| match p.hit(mx, my) {
                Some(h @ (Hit::Volume | Hit::Brightness)) if p.fraction_hit(mx, my) => {
                    p.drag = Some(h);
                    let f = p.fraction(mx);
                    p.apply(h, f, false);
                    true
                }
                _ => false,
            });
            if grabbed == Some(true) {
                SetCapture(hwnd);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (mx, my) = xy(lp);
            with(|p| {
                if let Some(d) = p.drag {
                    let f = p.fraction(mx);
                    p.apply(d, f, false);
                } else {
                    let h = p.hit(mx, my);
                    if h != p.hover {
                        p.hover = h;
                        p.render();
                    }
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (mx, my) = xy(lp);
            let was_drag = with(|p| {
                if let Some(d) = p.drag.take() {
                    let f = p.fraction(mx);
                    p.apply(d, f, true);
                    true
                } else {
                    false
                }
            });
            if was_drag == Some(true) {
                let _ = ReleaseCapture();
                return LRESULT(0);
            }
            with(|p| match p.hit(mx, my) {
                Some(Hit::Bluetooth) => {
                    let to = controls::bt() != Bt::On;
                    if controls::bt() != Bt::Missing {
                        controls::bt_set(to, p.bar);
                        p.render();
                    }
                }
                Some(Hit::Mute) => {
                    let (v, m) = p.vol.unwrap_or((0.0, false));
                    controls::set_mute(!m);
                    p.vol = Some((v, !m));
                    p.render();
                }
                _ => {}
            });
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = (wp.0 >> 16) as i16 as f32 / 120.0;
            with(|p| match p.hover {
                Some(Hit::Volume | Hit::Mute) => {
                    let (v, _) = p.vol.unwrap_or((0.0, false));
                    p.apply(Hit::Volume, (v + delta * 0.05).clamp(0.0, 1.0), true);
                }
                Some(Hit::Brightness) => {
                    if let Some(b) = p.bri {
                        p.apply(Hit::Brightness, (b + delta * 0.05).clamp(0.0, 1.0), true);
                    }
                }
                _ => {}
            });
            LRESULT(0)
        }
        WM_KEYDOWN if wp.0 as u16 == VK_ESCAPE.0 => {
            hide();
            LRESULT(0)
        }
        // Clicked somewhere else: close.
        WM_ACTIVATE => {
            if (wp.0 & 0xFFFF) as u32 == WA_INACTIVE && is_visible() {
                hide();
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

impl Panel {
    /// Is the point on a slider's track area (where pressing starts a drag)?
    fn fraction_hit(&self, px: i32, py: i32) -> bool {
        let (lx, ly) = (px as f32 / self.scale - M, py as f32 / self.scale - M);
        lx >= SX0 - 8.0 && lx <= SX1 + 10.0 && [1usize, 2].iter().any(|&i| ly >= ty(i) + 26.0 && ly <= ty(i) + TH)
    }
}

/// Text with a soft dark shadow under it, so white text stays readable on clear glass.
fn stext(c: &mut Ctx, t: &str, x: f32, base: f32, size: f32, alpha: f32, max_w: f32) {
    c.text(t, x, base + 0.9, size, [0, 0, 0], alpha * 0.55, max_w);
    c.text(t, x + 0.0, base, size, [255, 255, 255], alpha, max_w);
}
