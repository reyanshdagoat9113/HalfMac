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
const WM_REFIT: u32 = WM_APP + 6;

/// One island window (one per connected display). Everything you see on all of them at once
/// (page, media, timer, limits) lives in `Shared`; this holds only what is per display.
struct Island {
    hwnd: HWND,
    /// The island on the primary display: owns the hotkey, the clocks and the data threads.
    core: bool,
    /// Which display this island is on (HMONITOR), its area and its scale.
    mon: isize,
    rect: RECT,
    /// Scale used for drawing: the display's scale times the size setting.
    scale: f32,
    /// The display's own scale (keeps the island centered in the top bar, whatever its size).
    mscale: f32,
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
    /// Is this island currently expanded (or opening)?
    exp: bool,
    hover: Option<Hit>,
    text: Option<Rc<RefCell<TextRenderer>>>,
    /// Blurred screen behind the whole window, for the acrylic look.
    backdrop: Option<Pixmap>,
}

/// State every island shows.
struct Shared {
    page: usize,
    media: MediaInfo,
    art: Option<Pixmap>,
    timer: Timer,
    res: Resources,
    usage: LimitState,
    alert_at: Option<Instant>,
    clock_on: bool,
    res_on: bool,
    /// How many islands are expanded right now.
    open: usize,
    /// The core island's window (the clocks run on it).
    core: isize,
    /// The three AI tool logos (Claude, Codex, Antigravity).
    logos: [Option<Pixmap>; 3],
}

thread_local! {
    /// One island per connected display.
    static ISLAND: RefCell<Vec<Island>> = const { RefCell::new(Vec::new()) };
    static SH: RefCell<Shared> = RefCell::new(Shared {
        page: 0,
        media: MediaInfo::EMPTY,
        art: None,
        timer: Timer::new(),
        res: Resources::new(),
        usage: LimitState::Loading,
        alert_at: None,
        clock_on: false,
        res_on: false,
        open: 0,
        core: 0,
        logos: [None, None, None],
    });
}

/// Run on the core (primary) island.
fn with<R>(f: impl FnOnce(&mut Island) -> R) -> Option<R> {
    ISLAND.with(|i| i.try_borrow_mut().ok().and_then(|mut g| g.iter_mut().find(|x| x.core).map(f)))
}

/// Run on the island that owns this window.
fn with_hwnd<R>(hwnd: HWND, f: impl FnOnce(&mut Island) -> R) -> Option<R> {
    ISLAND.with(|i| i.try_borrow_mut().ok().and_then(|mut g| g.iter_mut().find(|x| x.hwnd == hwnd).map(f)))
}

/// Run on every island.
fn with_all(mut f: impl FnMut(&mut Island)) {
    ISLAND.with(|i| {
        if let Ok(mut g) = i.try_borrow_mut() {
            g.iter_mut().for_each(&mut f);
        }
    });
}

fn sh<R>(f: impl FnOnce(&mut Shared) -> R) -> R {
    SH.with(|s| f(&mut s.borrow_mut()))
}

fn render_all() {
    with_all(|is| is.render());
}

/// Create the island windows (one per display) and start the helper threads. The message loop lives in main.
pub fn init() -> Result<()> {
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            lpszClassName: w!("MyWindowsIsland"),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        RegisterClassW(&wc);

        crate::settings::load();
        sh(|s| s.logos = ai::logo_bytes().map(crate::ui::decode_png));
        sync_monitors();
        let core = with(|is| (is.hwnd, is.scale)).ok_or_else(windows::core::Error::from_win32)?;
        sh(|s| s.core = core.0 .0 as isize);

        // COM (needed for the audio controls).
        let _ = OleInitialize(None);

        // Ctrl+Alt+C opens the AI tool. Silently skipped if another app already owns the combo.
        let _ = RegisterHotKey(core.0, HOTKEY_ID, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, 'C' as u32);

        let _ = crate::aipanel::init(core.1);
        media::start(core.0 .0 as isize);
        ai::start(core.0 .0 as isize);
    }
    Ok(())
}

/// One island window on one display.
unsafe fn create_island(m: &crate::ui::Mon, core: bool) -> Result<()> {
    let hinst = GetModuleHandleW(None)?;
    let scale = m.scale * crate::settings::size_factor();
    let cw = (CANVAS_W * scale).round() as i32;
    let ch = (CANVAS_H * scale).round() as i32;
    let x = m.rect.left + ((m.rect.right - m.rect.left) - cw) / 2;

    let hwnd = CreateWindowExW(
        WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
        w!("MyWindowsIsland"),
        w!("HalfMac island"),
        WS_POPUP,
        x,
        m.rect.top,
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
    crate::glass::exclude_from_capture(hwnd);
    ISLAND.with(|i| {
        i.borrow_mut().push(Island {
            hwnd,
            core,
            mon: m.h,
            rect: m.rect,
            scale,
            mscale: m.scale,
            canvas: (cw, ch),
            mem_dc,
            dib,
            bits,
            pm: None,
            w: Spring::new(cw0),
            h: Spring::new(ch0),
            tracking: false,
            anim_on: false,
            exp: false,
            hover: None,
            text: crate::text::shared(),
            backdrop: None,
        });
    });
    with_hwnd(hwnd, |is| {
        is.refresh_backdrop();
        is.render();
    });
    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    Ok(())
}

unsafe fn destroy_island(hwnd: HWND) {
    let gone = ISLAND.with(|i| {
        let mut g = i.borrow_mut();
        g.iter().position(|x| x.hwnd == hwnd).map(|k| g.remove(k))
    });
    if let Some(is) = gone {
        if is.exp {
            sh(|s| s.open = s.open.saturating_sub(1));
        }
        let _ = DestroyWindow(is.hwnd);
        let _ = DeleteDC(is.mem_dc);
        let _ = DeleteObject(is.dib);
    }
}

/// Make the set of islands match the connected displays: re-fit the ones that stay, add new
/// ones, drop the ones whose display is gone. The core island always sits on the primary display.
fn sync_monitors() {
    let mut mons = crate::ui::monitors();
    if mons.is_empty() {
        return;
    }
    if !crate::settings::ALL_DISPLAYS.load(std::sync::atomic::Ordering::Relaxed) {
        mons.truncate(1); // primary display only
    }
    let snap: Vec<(HWND, bool, isize)> = ISLAND.with(|i| i.borrow().iter().map(|x| (x.hwnd, x.core, x.mon)).collect());
    let refit = |hwnd: HWND, m: &crate::ui::Mon| {
        with_hwnd(hwnd, |is| {
            is.mon = m.h;
            is.place(m.rect, m.scale);
        });
    };
    unsafe {
        match snap.iter().find(|s| s.1) {
            Some(core) => refit(core.0, &mons[0]),
            None => {
                let _ = create_island(&mons[0], true);
            }
        }
        for m in mons.iter().skip(1) {
            match snap.iter().find(|s| !s.1 && s.2 == m.h) {
                Some(s) => refit(s.0, m),
                None => {
                    let _ = create_island(m, false);
                }
            }
        }
        for s in snap.iter().filter(|s| !s.1 && !mons.iter().skip(1).any(|m| m.h == s.2)) {
            destroy_island(s.0);
        }
    }
    raise();
}

/// The island window on the display with this area (the top bar keeps itself just below it).
pub fn hwnd_for(area: RECT) -> Option<HWND> {
    ISLAND.with(|i| {
        i.try_borrow().ok().and_then(|g| {
            g.iter()
                .find(|x| (x.rect.left, x.rect.top, x.rect.right, x.rect.bottom) == (area.left, area.top, area.right, area.bottom))
                .map(|x| x.hwnd)
        })
    })
}

/// A fullscreen app started / ended on the display `rect`: hide the island there.
pub fn on_fullscreen(rect: RECT, on: bool) {
    with_all(|is| unsafe {
        if (is.rect.left, is.rect.top, is.rect.right, is.rect.bottom) == (rect.left, rect.top, rect.right, rect.bottom) {
            let _ = ShowWindow(is.hwnd, if on { SW_HIDE } else { SW_SHOWNOACTIVATE });
        }
    });
}

/// Put the islands back above the top bars (both are topmost windows).
/// Re-fit the islands after a size or display setting changed.
pub fn refit() {
    with(|is| unsafe {
        let _ = PostMessageW(is.hwnd, WM_REFIT, WPARAM(0), LPARAM(0));
    });
}

pub fn raise() {
    with_all(|is| unsafe {
        let _ = SetWindowPos(is.hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    });
}

// ---------------------------------------------------------------- the island itself

/// Run the 500 ms clock (on the core island's window) only while it has something to do.
fn sync_clock() {
    let (need, was, core) = sh(|s| (s.timer.running() || s.alert_at.is_some(), s.clock_on, s.core));
    unsafe {
        if need && !was {
            SetTimer(HWND(core as *mut c_void), TIMER_CLOCK, CLOCK_MS, None);
            sh(|s| s.clock_on = true);
        } else if !need && was {
            let _ = KillTimer(HWND(core as *mut c_void), TIMER_CLOCK);
            sh(|s| s.clock_on = false);
        }
    }
}

fn clock_tick() {
    let fired = sh(|s| s.timer.tick());
    if fired {
        use std::sync::atomic::Ordering::Relaxed;
        if crate::settings::TIMER_BEEP.load(Relaxed) {
            unsafe {
                let _ = MessageBeep(MB_ICONASTERISK);
            }
        }
        if crate::settings::TIMER_POPUP.load(Relaxed) {
            sh(|s| s.alert_at = Some(Instant::now()));
            with_all(|is| is.set_expanded(true));
            sh(|s| s.page = 1);
        }
    }
    let mut touched = false;
    with_all(|is| touched |= is.tracking);
    let over = sh(|s| s.alert_at.map_or(false, |t| !touched && t.elapsed() > Duration::from_secs(ALERT_SECS)));
    if over {
        sh(|s| s.alert_at = None);
        with_all(|is| is.set_expanded(false));
    }
    sync_clock();
    render_all();
}

impl Island {
    /// Put the island at the top-center of the display `rect` (with that display's scale).
    fn place(&mut self, rect: RECT, mscale: f32) {
        self.mscale = mscale;
        let scale = mscale * crate::settings::size_factor();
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

    /// Where the pill's top edge is in the canvas: centered in the top bar.
    fn top(&self) -> f32 {
        ((BAR_H * self.mscale - COLLAPSED.1 * self.scale) / 2.0).max(0.0)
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

    /// Sample CPU/memory once a second, only while some island shows the Resources page expanded.
    fn sync_res(&mut self) {
        let (need, was, core) = sh(|s| (s.page == 2 && s.open > 0, s.res_on, s.core));
        unsafe {
            if need && !was {
                sh(|s| {
                    s.res.sample();
                    s.res_on = true;
                });
                SetTimer(HWND(core as *mut c_void), TIMER_RES, 1000, None);
            } else if !need && was {
                let _ = KillTimer(HWND(core as *mut c_void), TIMER_RES);
                sh(|s| {
                    s.res.pause();
                    s.res_on = false;
                });
            }
        }
    }

    fn set_expanded(&mut self, expanded: bool) {
        if expanded {
            self.refresh_backdrop();
        }
        if expanded && !self.exp {
            // Opening: maybe always start on a fixed page.
            let sp = crate::settings::START_PAGE.load(std::sync::atomic::Ordering::Relaxed);
            if sp > 0 && sh(|s| s.alert_at.is_none()) {
                sh(|s| s.page = sp as usize - 1);
            }
        }
        if expanded != self.exp {
            self.exp = expanded;
            sh(|s| {
                if expanded {
                    s.open += 1;
                } else {
                    s.open = s.open.saturating_sub(1);
                }
            });
        }
        let (w, h) = if expanded { EXPANDED } else { COLLAPSED };
        self.w.target = w * self.scale;
        self.h.target = h * self.scale;
        if expanded && sh(|s| s.page) == 3 {
            ai::refresh();
        }
        if !self.anim_on {
            unsafe { SetTimer(self.hwnd, TIMER_ANIM, FRAME_MS, None) };
            self.anim_on = true;
        }
        self.sync_res();
    }

    /// Returns true once both springs have come to rest.
    fn tick(&mut self) -> bool {
        let dt = FRAME_MS as f32 / 1000.0;
        let (k, d) = crate::settings::spring();
        self.w.step_with(dt, k, d);
        self.h.step_with(dt, k, d);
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

    /// Canvas pixel -> dp relative to the pill's top-left.
    fn local(&self, px: i32, py: i32) -> (f32, f32) {
        let s = self.scale;
        let x = (self.canvas.0 as f32 - self.w.pos) / 2.0;
        let y = self.top();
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
        let (page, media_on) = sh(|s| (s.page, s.media.active));
        match page {
            0 if media_on => {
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
        sh(|s| s.page = p % PAGES);
        self.hover = None;
        if p % PAGES == 3 {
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
                sh(|s| {
                    s.timer.click(hit);
                    if matches!(hit, Hit::TimerReset) {
                        s.alert_at = None;
                    }
                });
                sync_clock();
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
        let y = self.top();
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
        let hover = self.hover;
        SH.with(|c| {
            let g = c.borrow();
            let view = View {
                media: &g.media,
                art: g.art.as_ref(),
                timer: &g.timer,
                res: &g.res,
                usage: &g.usage,
                logos: &g.logos,
                page: g.page,
                hover,
            };
            let mut text_guard = self.text.as_ref().map(|t| t.borrow_mut());
            let mut ctx = Ctx { pm: &mut pm, text: text_guard.as_deref_mut(), logo: g.logos[ai::tool_index()].as_ref(), x, y, w, h, s: s * ZOOM, fade: progress * progress, style: Default::default() };
            draw_content(&mut ctx, &view);
        });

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
            // Every island gets this; only the core one does the work (it adds/removes the others).
            if with_hwnd(hwnd, |is| is.core) == Some(true) {
                sync_monitors();
                // Windows can report the new scale a moment late: check once more shortly after.
                SetTimer(hwnd, TIMER_DISPLAY, 800, None);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (mx, my) = xy(lp);
            with_hwnd(hwnd, |is| {
                if !is.tracking {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                    is.tracking = true;
                    if !crate::settings::OPEN_ON_CLICK.load(std::sync::atomic::Ordering::Relaxed) {
                        is.set_expanded(true);
                    }
                }
                let h = is.hit_test(mx, my);
                is.set_hover(h);
            });
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            with_hwnd(hwnd, |is| {
                is.tracking = false;
                is.hover = None;
                is.set_expanded(false);
                is.render();
            });
            sh(|s| s.alert_at = None);
            sync_clock();
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = (wp.0 >> 16) as i16;
            with_hwnd(hwnd, |is| {
                if is.progress() > 0.5 && delta != 0 && crate::settings::SCROLL_PAGES.load(std::sync::atomic::Ordering::Relaxed) {
                    let page = sh(|s| s.page);
                    let next = if delta < 0 { page + 1 } else { page + PAGES - 1 };
                    is.set_page(next);
                }
            });
            render_all(); // the page is the same on every display
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (mx, my) = xy(lp);
            with_hwnd(hwnd, |is| {
                if crate::settings::OPEN_ON_CLICK.load(std::sync::atomic::Ordering::Relaxed) && !is.exp {
                    is.set_expanded(true); // click mode: the first click opens it
                } else if let Some(h) = is.hit_test(mx, my) {
                    is.click(h);
                }
            });
            render_all();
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
            // The pop-up goes just under the open pill.
            if let Some((h, s, below)) = with_hwnd(hwnd, |is| (is.hwnd, is.mscale, is.top() + EXPANDED.1 * is.scale)) {
                crate::aipanel::toggle(h, s, below);
            }
            LRESULT(0)
        }
        m if m == WM_REFIT => {
            sync_monitors(); // size / displays setting changed
            LRESULT(0)
        }
        WM_HOTKEY => {
            ai::launch();
            LRESULT(0)
        }
        WM_MEDIA => {
            let info = media::latest();
            let art = info.art.as_ref().and_then(|a| Pixmap::from_vec(a.rgba.clone(), IntSize::from_wh(a.size, a.size)?));
            sh(|s| {
                s.media = info;
                s.art = art;
            });
            render_all();
            LRESULT(0)
        }
        WM_USAGE => {
            sh(|s| s.usage = ai::latest());
            render_all();
            LRESULT(0)
        }
        WM_TIMER => {
            match wp.0 {
                TIMER_ANIM => {
                    with_hwnd(hwnd, |is| {
                        is.tick();
                    });
                }
                TIMER_DISPLAY => {
                    let _ = KillTimer(hwnd, TIMER_DISPLAY);
                    sync_monitors();
                }
                TIMER_CLOCK => clock_tick(),
                TIMER_RES => {
                    sh(|s| s.res.sample());
                    render_all();
                }
                _ => {}
            }
            LRESULT(0)
        }
        // (Closing a second display's island, when that display is unplugged, must not quit.)
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
