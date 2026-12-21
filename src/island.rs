//! The Dynamic Island: a black pill at the top-center of the primary screen.
//!
//! How it works:
//! - One borderless, topmost, click-through-where-transparent layered window.
//! - We draw the pill ourselves with tiny-skia into a 32-bit DIB and hand it to
//!   `UpdateLayeredWindow` (per-pixel alpha, so the corners are properly anti-aliased).
//! - Hover expands it with a spring animation. The animation timer only runs while the
//!   pill is moving, and the 500 ms clock only runs while a timer is counting, so the
//!   idle cost is ~0.
//! - Four pages (media, timer, resources, Claude). Switch with the mouse wheel or the
//!   dots on the right edge.

use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::null_mut;
use std::time::{Duration, Instant};

use tiny_skia::{Color, FillRule, FilterQuality, IntSize, Paint, Pattern, Pixmap, SpreadMode, Transform};
use windows::core::{w, Result};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::OleInitialize;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, TrackMouseEvent, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, TME_LEAVE,
    TRACKMOUSEEVENT,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::ai::{self, LimitState, WM_USAGE};
use crate::draw::rounded_rect;
use crate::media::{self, Cmd, MediaInfo, WM_MEDIA};
use crate::spring::Spring;
use crate::text::TextRenderer;
use std::rc::Rc;
use crate::timer::{self, Timer};
use crate::resources::Resources;
use crate::ui::{draw_nav, nav_hit, pause_icon, play_icon, skip_icon, Ctx, Hit, ACCENT, BAR_H, PILL_H, PILL_W};

// Sizes in device-independent pixels (multiplied by the DPI scale at runtime).
/// The pages are laid out for PILL_W x PILL_H; when expanded everything is drawn this much bigger.
const ZOOM: f32 = 1.08;
const CANVAS_W: f32 = PILL_W * ZOOM + 40.0;
const CANVAS_H: f32 = PILL_H * ZOOM + 36.0;
const COLLAPSED: (f32, f32) = (64.0, 18.0);
/// Puts the resting pill in the vertical middle of the top bar.
const TOP_MARGIN: f32 = (BAR_H - COLLAPSED.1) / 2.0;
const EXPANDED: (f32, f32) = (PILL_W * ZOOM, PILL_H * ZOOM);
const EXPANDED_RADIUS: f32 = 22.0;
/// Thin white outline around the pill (dp, alpha 0-255).
const OUTLINE_W: f32 = 1.0;
const OUTLINE_A: u8 = 180;

const TIMER_ANIM: usize = 1;
const TIMER_CLOCK: usize = 2;
const TIMER_RES: usize = 3;
const TIMER_DISPLAY: usize = 4;
const FRAME_MS: u32 = 16;
const CLOCK_MS: u32 = 500;
const PAGES: usize = 4;
const ALERT_SECS: u64 = 10;
const HOTKEY_ID: i32 = 1;
const WM_AIPANEL: u32 = WM_APP + 5;

struct Island {
    hwnd: HWND,
    scale: f32,
    /// The display the island is on right now (it follows the mouse / focus between displays).
    rect: RECT,
    canvas: (i32, i32),
    mem_dc: HDC,
    dib: HBITMAP,
    bits: *mut c_void,
    /// Reused every frame so we don't allocate ~hundreds of KB 60 times a second.
    pm: Option<Pixmap>,
    w: Spring,
    h: Spring,
    tracking: bool,
    anim_on: bool,
    clock_on: bool,
    res_on: bool,
    page: usize,
    hover: Option<Hit>,
    // page state
    media: MediaInfo,
    art: Option<Pixmap>,
    timer: Timer,
    res: Resources,
    usage: LimitState,
    // interaction state
    alert_at: Option<Instant>,
    text: Option<Rc<RefCell<TextRenderer>>>,
    /// The three AI tool logos (Claude, Codex, Antigravity).
    logos: [Option<Pixmap>; 3],
    /// Blurred screen behind the whole window, for the acrylic look.
    backdrop: Option<Pixmap>,
}

thread_local! {
    static ISLAND: RefCell<Option<Island>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Island) -> R) -> Option<R> {
    ISLAND.with(|i| i.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

/// Create the island window and start its helper threads. The message loop lives in main.
pub fn init() -> Result<()> {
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

        let scale = crate::ui::dpi_scale();
        let cw = (CANVAS_W * scale).round() as i32;
        let ch = (CANVAS_H * scale).round() as i32;
        let x = (GetSystemMetrics(SM_CXSCREEN) - cw) / 2;

        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class,
            w!("HalfMac island"),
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
                rect: RECT { left: 0, top: 0, right: GetSystemMetrics(SM_CXSCREEN), bottom: GetSystemMetrics(SM_CYSCREEN) },
                canvas: (cw, ch),
                mem_dc,
                dib,
                bits,
                pm: None,
                w: Spring::new(cw0),
                h: Spring::new(ch0),
                tracking: false,
                anim_on: false,
                clock_on: false,
                res_on: false,
                page: 0,
                hover: None,
                media: MediaInfo::EMPTY,
                art: None,
                timer: Timer::new(),
                res: Resources::new(),
                usage: LimitState::Loading,
                alert_at: None,
                text: crate::text::shared(),
                logos: ai::logo_bytes().map(crate::ui::decode_png),
                backdrop: None,
            });
            crate::glass::exclude_from_capture(hwnd);
            let mut g = i.borrow_mut();
            let is = g.as_mut().unwrap();
            is.refresh_backdrop();
            is.render();
        });

        // COM (needed for the audio controls).
        let _ = OleInitialize(None);

        // Ctrl+Alt+C opens Claude. Silently skipped if another app already owns the combo.
        let _ = RegisterHotKey(hwnd, HOTKEY_ID, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, 'C' as u32);

        let _ = crate::aipanel::init(scale);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        media::start(hwnd.0 as isize);
        ai::start(hwnd.0 as isize);

    }
    Ok(())
}

/// The island's window handle (the top bar keeps itself just below it).
pub fn hwnd() -> Option<HWND> {
    with(|is| is.hwnd)
}

/// Move the island to another display (only while it is resting, so it never jumps away
/// from under the mouse). Cheap when it is already there.
pub fn follow(rect: RECT, scale: f32) {
    with(|is| {
        let same = (is.rect.left, is.rect.top, is.rect.right, is.rect.bottom) == (rect.left, rect.top, rect.right, rect.bottom);
        let resting = is.h.target <= COLLAPSED.1 * is.scale + 1.0;
        if !same && resting {
            is.place(rect, scale);
        }
    });
}

/// A fullscreen app started / ended on the display `rect`: hide the island if it is there.
pub fn on_fullscreen(rect: RECT, on: bool) {
    let here = with(|is| (is.rect.left, is.rect.top, is.rect.right, is.rect.bottom) == (rect.left, rect.top, rect.right, rect.bottom));
    if here == Some(true) {
        set_visible(!on);
    }
}

/// Put the island back above the top bar (both are topmost windows).
pub fn raise() {
    with(|is| unsafe {
        let _ = SetWindowPos(is.hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    });
}

/// Hide while a fullscreen app (video, game) is in front.
pub fn set_visible(visible: bool) {
    with(|is| unsafe {
        let _ = ShowWindow(is.hwnd, if visible { SW_SHOWNOACTIVATE } else { SW_HIDE });
    });
}

// ---------------------------------------------------------------- the island itself

impl Island {
    /// The screens changed (plugged/unplugged, resolution or scale): stay on the same display
    /// if it still exists, otherwise go to the primary one.
    fn on_display(&mut self) {
        let mons = crate::ui::monitors();
        let Some(first) = mons.first() else { return };
        let same = |m: &&crate::ui::Mon| (m.rect.left, m.rect.top, m.rect.right, m.rect.bottom) == (self.rect.left, self.rect.top, self.rect.right, self.rect.bottom);
        let m = *mons.iter().find(same).unwrap_or(first);
        self.place(m.rect, m.scale);
    }

    /// Put the island at the top-center of the display `rect` (with that display's scale).
    fn place(&mut self, rect: RECT, scale: f32) {
        let (cw, ch) = ((CANVAS_W * scale).round() as i32, (CANVAS_H * scale).round() as i32);
        unsafe {
            if (cw, ch) != self.canvas {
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
                if let Ok(dib) = CreateDIBSection(self.mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
                    SelectObject(self.mem_dc, dib);
                    let _ = DeleteObject(self.dib);
                    self.dib = dib;
                    self.bits = bits;
                    self.canvas = (cw, ch);
                    self.pm = None;
                }
            }
            if scale != self.scale {
                let k = scale / self.scale;
                self.w.rescale(k);
                self.h.rescale(k);
                self.scale = scale;
            }
            self.rect = rect;
            let x = rect.left + ((rect.right - rect.left) - self.canvas.0) / 2;
            let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, x, rect.top, self.canvas.0, self.canvas.1, SWP_NOACTIVATE);
        }
        self.backdrop = None;
        self.render();
    }

    fn progress(&self) -> f32 {
        ((self.w.pos - COLLAPSED.0 * self.scale) / ((EXPANDED.0 - COLLAPSED.0) * self.scale)).clamp(0.0, 1.0)
    }

    fn refresh_backdrop(&mut self) {
        unsafe {
            let mut r = RECT::default();
            let _ = GetWindowRect(self.hwnd, &mut r);
            self.backdrop = crate::glass::backdrop(r.left, r.top, self.canvas.0, self.canvas.1, 14.0, self.scale);
        }
    }

    /// Sample CPU/memory once a second, only while the Resources page is showing.
    fn sync_res(&mut self) {
        let need = self.page == 2 && self.h.target > COLLAPSED.1 * self.scale + 1.0;
        unsafe {
            if need && !self.res_on {
                self.res.sample();
                SetTimer(self.hwnd, TIMER_RES, 1000, None);
                self.res_on = true;
            } else if !need && self.res_on {
                let _ = KillTimer(self.hwnd, TIMER_RES);
                self.res.pause();
                self.res_on = false;
            }
        }
    }

    fn set_expanded(&mut self, expanded: bool) {
        if expanded {
            self.refresh_backdrop();
        }
        let (w, h) = if expanded { EXPANDED } else { COLLAPSED };
        self.w.target = w * self.scale;
        self.h.target = h * self.scale;
        if expanded && self.page == 3 {
            ai::refresh();
        }
        if !self.anim_on {
            unsafe { SetTimer(self.hwnd, TIMER_ANIM, FRAME_MS, None) };
            self.anim_on = true;
        }
        self.sync_res();
    }

    /// Run the 500 ms clock only while it has something to do.
    fn sync_clock(&mut self) {
        let need = self.timer.running() || self.alert_at.is_some();
        unsafe {
            if need && !self.clock_on {
                SetTimer(self.hwnd, TIMER_CLOCK, CLOCK_MS, None);
                self.clock_on = true;
            } else if !need && self.clock_on {
                let _ = KillTimer(self.hwnd, TIMER_CLOCK);
                self.clock_on = false;
            }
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
                let _ = KillTimer(self.hwnd, TIMER_ANIM);
            }
            self.anim_on = false;
            return true;
        }
        self.render();
        false
    }

    fn clock_tick(&mut self) {
        if self.timer.tick() {
            unsafe {
                let _ = MessageBeep(MB_ICONASTERISK);
            }
            self.page = 1;
            self.alert_at = Some(Instant::now());
            self.set_expanded(true);
        }
        if let Some(t) = self.alert_at {
            if !self.tracking && t.elapsed() > Duration::from_secs(ALERT_SECS) {
                self.alert_at = None;
                self.set_expanded(false);
            }
        }
        self.sync_clock();
        self.render();
    }

    /// Canvas pixel -> dp relative to the pill's top-left.
    fn local(&self, px: i32, py: i32) -> (f32, f32) {
        let s = self.scale;
        let x = (self.canvas.0 as f32 - self.w.pos) / 2.0;
        let y = TOP_MARGIN * s;
        ((px as f32 - x) / (s * ZOOM), (py as f32 - y) / (s * ZOOM))
    }

    fn hit_test(&self, px: i32, py: i32) -> Option<Hit> {
        if self.progress() < 0.9 {
            return None;
        }
        let (lx, ly) = self.local(px, py);
        if let Some(i) = nav_hit(lx, ly) {
            return Some(Hit::Tab(i));
        }
        match self.page {
            0 if self.media.active => {
                (0..3).find(|&i| (lx - media_btn_x(i)).abs() <= 17.0 && (ly - BTN_Y).abs() <= 13.0).map(Hit::Media)
            }
            1 => timer::hit(lx, ly),
            3 => ai::hit(lx, ly),
            _ => None,
        }
    }

    fn set_hover(&mut self, h: Option<Hit>) {
        if self.hover != h {
            self.hover = h;
            self.render();
        }
    }

    fn set_page(&mut self, p: usize) {
        self.page = p % PAGES;
        self.hover = None;
        if self.page == 3 {
            ai::refresh();
        }
        self.sync_res();
        self.render();
    }

    fn click(&mut self, hit: Hit) {
        match hit {
            Hit::Tab(i) => return self.set_page(i),
            Hit::Media(0) => media::send(Cmd::Prev),
            Hit::Media(1) => media::send(Cmd::PlayPause),
            Hit::Media(_) => media::send(Cmd::Next),
            Hit::Chip(_) | Hit::TimerPlay | Hit::TimerReset => {
                self.timer.click(hit);
                if matches!(hit, Hit::TimerReset) {
                    self.alert_at = None;
                }
                self.sync_clock();
            }
            Hit::Claude => ai::launch(),
            // Opened after this click is fully handled (it creates and shows a window).
            Hit::AiGear => unsafe {
                let _ = PostMessageW(self.hwnd, WM_AIPANEL, WPARAM(0), LPARAM(0));
            },
        }
        self.render();
    }

    fn render(&mut self) {
        let (cw, ch) = self.canvas;
        let Some(mut pm) = self.pm.take().or_else(|| Pixmap::new(cw as u32, ch as u32)) else { return };
        pm.fill(Color::TRANSPARENT);

        let s = self.scale;
        let (w, h) = (self.w.pos, self.h.pos);
        let x = (cw as f32 - w) / 2.0;
        let y = TOP_MARGIN * s;
        // Capsule while small, softer corners when big.
        let r = (h / 2.0).min(EXPANDED_RADIUS * s);

        // Acrylic: blurred screen + dark tint. The resting pill is nearly solid so it stays
        // crisp; it turns more see-through as it grows.
        let prog = self.progress();
        if let Some(path) = rounded_rect(x, y, w, h, r) {
            let (tint, hl) = if self.backdrop.is_some() {
                ([12, 12, 18, (238.0 - 78.0 * prog) as u8], (46.0 * prog) as u8)
            } else {
                ([0, 0, 0, 245], 0)
            };
            crate::glass::fill_glass(&mut pm, &path, (x, y, w, h), self.backdrop.as_ref(), tint, hl, false, s);
        }
        // Thin white outline, kept just inside the pill's edge.
        let ow = OUTLINE_W * s;
        if let Some(path) = rounded_rect(x + ow / 2.0, y + ow / 2.0, w - ow, h - ow, (r - ow / 2.0).max(0.0)) {
            let mut op = Paint::default();
            op.set_color_rgba8(255, 255, 255, OUTLINE_A);
            op.anti_alias = true;
            let stroke = tiny_skia::Stroke { width: ow, ..Default::default() };
            pm.stroke_path(&path, &op, &stroke, Transform::identity(), None);
        }

        let progress = self.progress();
        let view = View {
            media: &self.media,
            art: self.art.as_ref(),
            timer: &self.timer,
            res: &self.res,
            usage: &self.usage,
            logos: &self.logos,
            page: self.page,
            hover: self.hover,
        };
        let mut text_guard = self.text.as_ref().map(|t| t.borrow_mut());
        let mut ctx = Ctx { pm: &mut pm, text: text_guard.as_deref_mut(), logo: self.logos[ai::tool_index()].as_ref(), x, y, w, h, s: s * ZOOM, fade: progress * progress, style: Default::default() };
        draw_content(&mut ctx, &view);

        // tiny-skia gives premultiplied RGBA; Windows wants premultiplied BGRA.
        let src = pm.data();
        unsafe {
            let dst = std::slice::from_raw_parts_mut(self.bits as *mut u8, src.len());
            for (d, p) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                d[0] = p[2];
                d[1] = p[1];
                d[2] = p[0];
                d[3] = p[3];
            }

            let mut rect = RECT::default();
            let _ = GetWindowRect(self.hwnd, &mut rect);
            let pos = POINT { x: rect.left, y: rect.top };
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
        self.pm = Some(pm);
    }
}

// Media page layout (dp).
const ART: (f32, f32, f32) = (18.0, 18.0, 52.0); // x, y, size
const TEXT_X: f32 = 84.0;
const TEXT_W: f32 = PILL_W - 32.0 - 8.0 - TEXT_X; // up to the tab column
const BTN_Y: f32 = 71.0;

fn media_btn_x(i: usize) -> f32 {
    TEXT_X + TEXT_W / 2.0 + [-42.0, 0.0, 42.0][i]
}

// ---------------------------------------------------------------- drawing

struct View<'a> {
    media: &'a MediaInfo,
    art: Option<&'a Pixmap>,
    timer: &'a Timer,
    res: &'a Resources,
    usage: &'a LimitState,
    logos: &'a [Option<Pixmap>; 3],
    page: usize,
    hover: Option<Hit>,
}

fn draw_content(c: &mut Ctx, v: &View) {
    let fade = c.fade;

    // Collapsed: a running timer wins; otherwise a green dot while music plays.
    if fade < 1.0 {
        c.fade = 1.0 - fade;
        let (cx, cy) = (c.w / c.s / 2.0, c.h / c.s / 2.0);
        if v.timer.active() {
            let (label, col) = if v.timer.done { ("Done".to_string(), ACCENT) } else { (v.timer.label(), [255, 255, 255]) };
            c.set_style(true, true);
            c.text_c(&label, cx, cy + 4.0, 11.0, col, 1.0);
            c.set_style(false, false);
        } else if v.media.playing {
            c.rrect(9.0, cy - 3.0, 6.0, 6.0, 3.0, [52, 199, 89, 255]);
        }
        c.fade = fade;
    }
    if fade <= 0.01 {
        return;
    }

    match v.page {
        0 => draw_media(c, v),
        1 => timer::draw(c, v.timer, v.hover),
        2 => crate::resources::draw(c, v.res),
        _ => ai::draw(c, v.usage, v.hover, v.logos),
    }

    draw_nav(c, v.page, v.hover);
}

fn draw_media(c: &mut Ctx, v: &View) {
    let m = v.media;
    if !(m.active && !m.title.is_empty()) {
        c.text("Nothing playing", 22.0, 50.0, 16.0, [255, 255, 255], 0.55, 230.0);
        return;
    }

    // Album art (rounded square), or a gray placeholder.
    if c.fits(ART.1 + ART.2) {
        let (ax, ay) = c.pt(ART.0, ART.1);
        let side = ART.2 * c.s;
        if let Some(path) = rounded_rect(ax, ay, side, side, 10.0 * c.s) {
            let mut p = Paint::default();
            p.anti_alias = true;
            match v.art {
                Some(img) => {
                    let k = side / img.width() as f32;
                    p.shader = Pattern::new(
                        img.as_ref(),
                        SpreadMode::Pad,
                        FilterQuality::Bilinear,
                        c.fade,
                        Transform::from_translate(ax, ay).pre_scale(k, k),
                    );
                }
                None => p.set_color_rgba8(58, 58, 62, (c.fade * 255.0) as u8),
            }
            c.pm.fill_path(&path, &p, FillRule::Winding, Transform::identity(), None);
        }
    }

    if c.fits(38.0) {
        c.set_style(true, false);
        c.text(&m.title, TEXT_X, 33.0, 15.0, [255, 255, 255], 1.0, TEXT_W);
        c.set_style(false, false);
    }
    if !m.artist.is_empty() && c.fits(56.0) {
        c.text(&m.artist, TEXT_X, 51.0, 12.0, [160, 160, 165], 1.0, TEXT_W);
    }

    if c.fits(BTN_Y + 14.0) {
        for i in 0..3 {
            let (cx, cy) = c.pt(media_btn_x(i), BTN_Y);
            if v.hover == Some(Hit::Media(i)) {
                c.rrect(media_btn_x(i) - 17.0, BTN_Y - 13.0, 34.0, 26.0, 9.0, [255, 255, 255, 40]);
            }
            let k = c.s * 1.15;
            let icon = match i {
                0 => skip_icon(cx, cy, k, true),
                1 if m.playing => pause_icon(cx, cy, k),
                1 => play_icon(cx, cy, k),
                _ => skip_icon(cx, cy, k, false),
            };
            if let Some(p) = icon {
                c.fill(&p, [255, 255, 255, 255]);
            }
        }
    }
}

// ---------------------------------------------------------------- window procedure

fn xy(lp: LPARAM) -> (i32, i32) {
    (lp.0 as i16 as i32, (lp.0 >> 16) as i16 as i32)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_DISPLAYCHANGE | WM_DPICHANGED => {
            with(|is| is.on_display());
            // Windows can report the new scale a moment late: check once more shortly after.
            SetTimer(hwnd, TIMER_DISPLAY, 800, None);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (mx, my) = xy(lp);
            with(|is| {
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
                let h = is.hit_test(mx, my);
                is.set_hover(h);
            });
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            with(|is| {
                is.tracking = false;
                is.hover = None;
                is.alert_at = None;
                is.set_expanded(false);
                is.sync_clock();
                is.render();
            });
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = (wp.0 >> 16) as i16;
            with(|is| {
                if is.progress() > 0.5 && delta != 0 {
                    let next = if delta < 0 { is.page + 1 } else { is.page + PAGES - 1 };
                    is.set_page(next);
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (mx, my) = xy(lp);
            with(|is| {
                if let Some(h) = is.hit_test(mx, my) {
                    is.click(h);
                }
            });
            LRESULT(0)
        }
        // The island has no taskbar entry: right-click quits.
        WM_RBUTTONUP => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        // Clicking must never activate the window or change what is in front of what.
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        m if m == WM_AIPANEL => {
            if let Some((h, s)) = with(|is| (is.hwnd, is.scale)) {
                crate::aipanel::toggle(h, s);
            }
            LRESULT(0)
        }
        WM_HOTKEY => {
            ai::launch();
            LRESULT(0)
        }
        WM_MEDIA => {
            with(|is| {
                is.media = media::latest();
                is.art = is.media.art.as_ref().and_then(|a| {
                    Pixmap::from_vec(a.rgba.clone(), IntSize::from_wh(a.size, a.size)?)
                });
                is.render();
            });
            LRESULT(0)
        }
        WM_USAGE => {
            with(|is| {
                is.usage = ai::latest();
                is.render();
            });
            LRESULT(0)
        }
        WM_TIMER => {
            match wp.0 {
                TIMER_ANIM => {
                    with(|is| {
                        is.tick();
                    });
                }
                TIMER_DISPLAY => {
                    let _ = KillTimer(hwnd, TIMER_DISPLAY);
                    with(|is| is.on_display());
                }
                TIMER_CLOCK => {
                    with(|is| is.clock_tick());
                }
                TIMER_RES => {
                    with(|is| {
                        is.res.sample();
                        is.render();
                    });
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
