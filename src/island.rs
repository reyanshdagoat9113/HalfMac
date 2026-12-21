//! The Dynamic Island: a black pill at the top-center of the primary screen.
//!
//! How it works:
//! - One borderless, topmost, click-through-where-transparent layered window.
//! - We draw the pill ourselves with tiny-skia into a 32-bit DIB and hand it to
//!   `UpdateLayeredWindow` (per-pixel alpha, so the corners are properly anti-aliased).
//! - Hover expands it with a spring animation. The timer only runs while animating,
//!   so the idle cost is ~0.

use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::null_mut;

use tiny_skia::{
    Color, FillRule, FilterQuality, IntSize, Paint, PathBuilder, Pattern, Pixmap, SpreadMode, Transform,
};
use windows::core::{w, Result};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::draw::rounded_rect;
use crate::media::{self, Cmd, MediaInfo, WM_MEDIA};
use crate::spring::Spring;
use crate::text::TextRenderer;

// Sizes in device-independent pixels (multiplied by the DPI scale at runtime).
const CANVAS_W: f32 = 300.0;
const CANVAS_H: f32 = 90.0;
const TOP_MARGIN: f32 = 6.0;
const COLLAPSED: (f32, f32) = (84.0, 22.0);
const EXPANDED: (f32, f32) = (240.0, 64.0);
const EXPANDED_RADIUS: f32 = 20.0;

const TIMER_ID: usize = 1;
const FRAME_MS: u32 = 16;

// Layout inside the expanded pill, in dp from the pill's top-left.
const ART_X: f32 = 12.0;
const ART_Y: f32 = 12.0;
const ART_SIZE: f32 = 40.0;
const TEXT_X: f32 = 60.0;
const RIGHT_PAD: f32 = 14.0;

fn play_icon(cx: f32, cy: f32, s: f32) -> Option<tiny_skia::Path> {
    let mut pb = PathBuilder::new();
    pb.move_to(cx - 4.0 * s, cy - 6.0 * s);
    pb.line_to(cx - 4.0 * s, cy + 6.0 * s);
    pb.line_to(cx + 6.0 * s, cy);
    pb.close();
    pb.finish()
}

fn pause_icon(cx: f32, cy: f32, s: f32) -> Option<tiny_skia::Path> {
    let mut pb = PathBuilder::new();
    pb.push_rect(tiny_skia::Rect::from_xywh(cx - 5.0 * s, cy - 6.0 * s, 3.5 * s, 12.0 * s)?);
    pb.push_rect(tiny_skia::Rect::from_xywh(cx + 1.5 * s, cy - 6.0 * s, 3.5 * s, 12.0 * s)?);
    pb.finish()
}

/// Triangle plus a bar. `back` mirrors it for "previous".
fn skip_icon(cx: f32, cy: f32, s: f32, back: bool) -> Option<tiny_skia::Path> {
    let d = if back { -1.0 } else { 1.0 };
    let mut pb = PathBuilder::new();
    pb.move_to(cx - 6.0 * d * s, cy - 5.5 * s);
    pb.line_to(cx - 6.0 * d * s, cy + 5.5 * s);
    pb.line_to(cx + 3.0 * d * s, cy);
    pb.close();
    let bar_x = if back { cx - 6.5 * s } else { cx + 4.0 * s };
    pb.push_rect(tiny_skia::Rect::from_xywh(bar_x, cy - 5.5 * s, 2.5 * s, 11.0 * s)?);
    pb.finish()
}

struct Island {
    hwnd: HWND,
    scale: f32,
    canvas: (i32, i32),
    mem_dc: HDC,
    bits: *mut c_void,
    w: Spring,
    h: Spring,
    tracking: bool,
    timer_on: bool,
    media: MediaInfo,
    art: Option<Pixmap>,
    hover_btn: Option<usize>,
    text: Option<TextRenderer>,
}

thread_local! {
    static ISLAND: RefCell<Option<Island>> = const { RefCell::new(None) };
}

pub fn run() -> Result<()> {
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        let class = w!("MyWindowsIsland");

        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        RegisterClassW(&wc);

        let scale = GetDpiForSystem() as f32 / 96.0;
        let cw = (CANVAS_W * scale).round() as i32;
        let ch = (CANVAS_H * scale).round() as i32;
        let x = (GetSystemMetrics(SM_CXSCREEN) - cw) / 2;

        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class,
            w!("my-windows island"),
            WS_POPUP,
            x,
            0,
            cw,
            ch,
            None,
            None,
            hinst,
            None,
        )?;

        // 32-bit top-down DIB that we draw into.
        let screen_dc = GetDC(None);
        let mem_dc = CreateCompatibleDC(screen_dc);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: cw,
                biHeight: -ch,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = null_mut();
        let dib = CreateDIBSection(screen_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)?;
        SelectObject(mem_dc, dib);
        ReleaseDC(None, screen_dc);

        let (cw0, ch0) = (COLLAPSED.0 * scale, COLLAPSED.1 * scale);
        ISLAND.with(|i| {
            *i.borrow_mut() = Some(Island {
                hwnd,
                scale,
                canvas: (cw, ch),
                mem_dc,
                bits,
                w: Spring::new(cw0),
                h: Spring::new(ch0),
                tracking: false,
                timer_on: false,
                media: MediaInfo::EMPTY,
                art: None,
                hover_btn: None,
                text: TextRenderer::load(),
            });
            i.borrow_mut().as_mut().unwrap().render();
        });

        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        media::start(hwnd.0 as isize);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}

impl Island {
    fn set_expanded(&mut self, expanded: bool) {
        let (w, h) = if expanded { EXPANDED } else { COLLAPSED };
        self.w.target = w * self.scale;
        self.h.target = h * self.scale;
        if !self.timer_on {
            unsafe { SetTimer(self.hwnd, TIMER_ID, FRAME_MS, None) };
            self.timer_on = true;
        }
    }

    /// Returns true once both springs have come to rest.
    fn tick(&mut self) -> bool {
        let dt = FRAME_MS as f32 / 1000.0;
        self.w.step(dt);
        self.h.step(dt);
        if self.w.settled() && self.h.settled() {
            self.w.snap();
            self.h.snap();
            self.render();
            unsafe {
                let _ = KillTimer(self.hwnd, TIMER_ID);
            }
            self.timer_on = false;
            return true;
        }
        self.render();
        false
    }

    /// Where the three buttons (prev, play/pause, next) sit, in canvas pixels.
    /// Uses the fully expanded layout, measured from the pill's current left/top edge.
    fn button_centers(&self) -> [(f32, f32); 3] {
        let s = self.scale;
        let (cw, _) = self.canvas;
        let x = (cw as f32 - self.w.pos) / 2.0;
        let y = TOP_MARGIN * s;
        let col_center = TEXT_X + (EXPANDED.0 - TEXT_X - RIGHT_PAD) / 2.0;
        let cy = y + 50.0 * s;
        [-34.0, 0.0, 34.0].map(|dx| (x + (col_center + dx) * s, cy))
    }

    /// True once the pill is (nearly) fully open and a player is active.
    fn controls_visible(&self) -> bool {
        let s = self.scale;
        let progress = (self.w.pos - COLLAPSED.0 * s) / ((EXPANDED.0 - COLLAPSED.0) * s);
        progress > 0.9 && self.media.active
    }

    fn button_at(&self, px: i32, py: i32) -> Option<usize> {
        if !self.controls_visible() {
            return None;
        }
        let s = self.scale;
        self.button_centers().iter().position(|&(cx, cy)| {
            (px as f32 - cx).abs() <= 14.0 * s && (py as f32 - cy).abs() <= 11.0 * s
        })
    }

    fn set_hover_btn(&mut self, b: Option<usize>) {
        if self.hover_btn != b {
            self.hover_btn = b;
            self.render();
        }
    }

    /// Everything inside the pill. It fades in as the pill grows, and text lines are
    /// skipped while they would still poke out of the bottom.
    fn draw_content(&mut self, pm: &mut Pixmap, x: f32, y: f32, w: f32, h: f32) {
        let s = self.scale;
        let progress = ((w - COLLAPSED.0 * s) / ((EXPANDED.0 - COLLAPSED.0) * s)).clamp(0.0, 1.0);
        let fade = progress * progress;

        // Small dot while collapsed and playing, so you can tell at a glance.
        if self.media.playing && fade < 1.0 {
            let mut p = Paint::default();
            p.set_color_rgba8(52, 199, 89, ((1.0 - fade) * 255.0) as u8);
            p.anti_alias = true;
            let r = 3.0 * s;
            if let Some(dot) = rounded_rect(x + 10.0 * s, y + h / 2.0 - r, r * 2.0, r * 2.0, r) {
                pm.fill_path(&dot, &p, FillRule::Winding, Transform::identity(), None);
            }
        }
        if fade <= 0.01 {
            return;
        }

        let full_h_ok = |off: f32| y + off * s <= y + h; // does this offset fit in the pill yet?
        let active = self.media.active && !self.media.title.is_empty();

        if !active {
            if let Some(text) = self.text.as_mut() {
                text.draw(pm, "Nothing playing", x + 16.0 * s, y + 28.0 * s, 14.0 * s,
                          [255, 255, 255], fade * 0.55, w - 32.0 * s);
            }
            return;
        }

        // Album art (rounded square), or a gray placeholder.
        if full_h_ok(52.0) {
            let (ax, ay, side) = (x + ART_X * s, y + ART_Y * s, ART_SIZE * s);
            if let Some(path) = rounded_rect(ax, ay, side, side, 8.0 * s) {
                let mut p = Paint::default();
                p.anti_alias = true;
                match &self.art {
                    Some(img) => {
                        let k = side / img.width() as f32;
                        p.shader = Pattern::new(
                            img.as_ref(),
                            SpreadMode::Pad,
                            FilterQuality::Bilinear,
                            fade,
                            Transform::from_translate(ax, ay).pre_scale(k, k),
                        );
                    }
                    None => p.set_color_rgba8(58, 58, 62, (fade * 255.0) as u8),
                }
                pm.fill_path(&path, &p, FillRule::Winding, Transform::identity(), None);
            }
        }

        // Title + artist.
        if let Some(text) = self.text.as_mut() {
            let tx = x + TEXT_X * s;
            let max_w = w - (TEXT_X + RIGHT_PAD) * s;
            if full_h_ok(28.0) {
                text.draw(pm, &self.media.title, tx, y + 24.0 * s, 13.0 * s, [255, 255, 255], fade, max_w);
            }
            if !self.media.artist.is_empty() && full_h_ok(42.0) {
                text.draw(pm, &self.media.artist, tx, y + 38.0 * s, 11.0 * s, [160, 160, 165], fade, max_w);
            }
        }

        // Buttons.
        if full_h_ok(60.0) {
            let centers = self.button_centers();
            for (i, &(cx, cy)) in centers.iter().enumerate() {
                if self.hover_btn == Some(i) {
                    let mut p = Paint::default();
                    p.set_color_rgba8(255, 255, 255, (fade * 40.0) as u8);
                    p.anti_alias = true;
                    if let Some(bg) = rounded_rect(cx - 14.0 * s, cy - 11.0 * s, 28.0 * s, 22.0 * s, 7.0 * s) {
                        pm.fill_path(&bg, &p, FillRule::Winding, Transform::identity(), None);
                    }
                }
                let mut p = Paint::default();
                p.set_color_rgba8(255, 255, 255, (fade * 255.0) as u8);
                p.anti_alias = true;
                let icon = match i {
                    0 => skip_icon(cx, cy, s, true),
                    1 if self.media.playing => pause_icon(cx, cy, s),
                    1 => play_icon(cx, cy, s),
                    _ => skip_icon(cx, cy, s, false),
                };
                if let Some(path) = icon {
                    pm.fill_path(&path, &p, FillRule::Winding, Transform::identity(), None);
                }
            }
        }
    }

    fn render(&mut self) {
        let (cw, ch) = self.canvas;
        let Some(mut pm) = Pixmap::new(cw as u32, ch as u32) else { return };

        let (w, h) = (self.w.pos, self.h.pos);
        let x = (cw as f32 - w) / 2.0;
        let y = TOP_MARGIN * self.scale;
        // Capsule while small, softer corners when big.
        let r = (h / 2.0).min(EXPANDED_RADIUS * self.scale);

        let mut paint = Paint::default();
        paint.set_color(Color::BLACK);
        paint.anti_alias = true;
        if let Some(path) = rounded_rect(x, y, w, h, r) {
            pm.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
        }
        self.draw_content(&mut pm, x, y, w, h);

        // tiny-skia gives premultiplied RGBA; Windows wants premultiplied BGRA.
        let src = pm.data();
        unsafe {
            let dst = std::slice::from_raw_parts_mut(self.bits as *mut u8, src.len());
            for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                d[0] = s[2];
                d[1] = s[1];
                d[2] = s[0];
                d[3] = s[3];
            }

            let mut pos = POINT::default();
            let mut rect = windows::Win32::Foundation::RECT::default();
            let _ = GetWindowRect(self.hwnd, &mut rect);
            pos.x = rect.left;
            pos.y = rect.top;
            let size = SIZE { cx: cw, cy: ch };
            let src_pt = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = UpdateLayeredWindow(
                self.hwnd,
                None,
                Some(&pos),
                Some(&size),
                self.mem_dc,
                Some(&src_pt),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEMOVE => {
            let (mx, my) = (lp.0 as i16 as i32, (lp.0 >> 16) as i16 as i32);
            ISLAND.with(|i| {
                if let Some(is) = i.borrow_mut().as_mut() {
                    if !is.tracking {
                        let mut tme = TRACKMOUSEEVENT {
                            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: hwnd,
                            dwHoverTime: 0,
                        };
                        let _ = TrackMouseEvent(&mut tme);
                        is.tracking = true;
                        is.set_expanded(true);
                    }
                    let b = is.button_at(mx, my);
                    is.set_hover_btn(b);
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (mx, my) = (lp.0 as i16 as i32, (lp.0 >> 16) as i16 as i32);
            let hit = ISLAND.with(|i| i.borrow().as_ref().and_then(|is| is.button_at(mx, my)));
            match hit {
                Some(0) => media::send(Cmd::Prev),
                Some(1) => media::send(Cmd::PlayPause),
                Some(2) => media::send(Cmd::Next),
                _ => {}
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            ISLAND.with(|i| {
                if let Some(is) = i.borrow_mut().as_mut() {
                    is.tracking = false;
                    is.hover_btn = None;
                    is.set_expanded(false);
                }
            });
            LRESULT(0)
        }
        WM_MEDIA => {
            ISLAND.with(|i| {
                if let Some(is) = i.borrow_mut().as_mut() {
                    is.media = media::latest();
                    is.art = is.media.art.as_ref().and_then(|a| {
                        Pixmap::from_vec(a.rgba.clone(), IntSize::from_wh(a.size, a.size)?)
                    });
                    is.render();
                }
            });
            LRESULT(0)
        }
        WM_TIMER => {
            ISLAND.with(|i| {
                if let Some(is) = i.borrow_mut().as_mut() {
                    is.tick();
                }
            });
            LRESULT(0)
        }
        // Right-click the island to quit (it has no taskbar entry).
        WM_RBUTTONUP => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
