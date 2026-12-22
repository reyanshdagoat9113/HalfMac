//! Settings pop-up: opened by the gear on the island's AI page. A glass card under the island
//! with three tabs:
//! - **AI:** which tool the page shows (Claude, Codex, Antigravity) and how often its limits refresh.
//! - **Behavior:** how the island opens (hover or click), which page it opens to, scrolling
//!   between pages, and what it does when the timer ends.
//! - **Display:** island size, animation speed, show on all displays, start at login.
//!
//! Like the quick-settings panel it only exists on screen while you use it: it closes when you
//! click anywhere else or press Esc, and costs nothing while hidden.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::Ordering::Relaxed;

use tiny_skia::Pixmap;
use windows::core::{w, Result};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::ai::{self, Tool};
use crate::canvas::Canvas;
use crate::draw::rounded_rect;
use crate::settings as cfg;
use crate::text::TextRenderer;
use crate::ui::Ctx;

// Layout (dp). The window is the body plus a margin that holds the soft shadow.
const M: f32 = 14.0;
const BODY_W: f32 = 280.0;
const BODY_H: f32 = 340.0;
const PAD: f32 = 20.0;
const TAB_Y: f32 = 16.0;
const TAB_H: f32 = 28.0;
const CONTENT_Y: f32 = 58.0;
const TILE: f32 = 58.0;
const SEG_H: f32 = 28.0;
const BLUE: [u8; 4] = [10, 132, 255, 255];

const TABS: [&str; 3] = ["AI", "Behavior", "Display"];
const POLLS: [u8; 4] = [1, 2, 5, 10];

#[derive(Clone, Copy, PartialEq)]
enum Id {
    Tool,
    Poll,
    Open,
    Page,
    Scroll,
    Beep,
    Pop,
    Size,
    Anim,
    AllDisp,
    Dock,
    Login,
}

enum Row {
    /// The three tool tiles.
    Tiles,
    /// A label and a row of choices.
    Seg(Id, &'static str, &'static [&'static str]),
    /// A label and an on/off switch.
    Toggle(Id, &'static str),
}

fn rows(tab: usize) -> &'static [Row] {
    match tab {
        0 => &[Row::Tiles, Row::Seg(Id::Poll, "Refresh limits every", &["1 min", "2 min", "5 min", "10 min"])],
        1 => &[
            Row::Seg(Id::Open, "Open the island with", &["Hover", "Click"]),
            Row::Seg(Id::Page, "Opens to", &["Last", "Media", "Timer", "CPU", "AI"]),
            Row::Toggle(Id::Scroll, "Scroll to switch pages"),
            Row::Toggle(Id::Beep, "Beep when timer ends"),
            Row::Toggle(Id::Pop, "Open island when timer ends"),
        ],
        _ => &[
            Row::Seg(Id::Size, "Island size", &["Small", "Normal", "Large"]),
            Row::Seg(Id::Anim, "Animation", &["Snappy", "Normal", "Relaxed"]),
            Row::Seg(Id::Dock, "Dock", &["Auto-hide", "Always shown"]),
            Row::Toggle(Id::AllDisp, "Show on all displays"),
            Row::Toggle(Id::Login, "Start HalfMac at login"),
        ],
    }
}

fn row_h(r: &Row) -> f32 {
    match r {
        Row::Tiles => 112.0,
        Row::Seg(..) => 62.0,
        Row::Toggle(..) => 40.0,
    }
}

/// Current choice (or 0/1 for a switch) of a setting.
fn value(id: Id) -> usize {
    match id {
        Id::Tool => ai::tool_index(),
        Id::Poll => POLLS.iter().position(|&m| m == ai::poll_mins()).unwrap_or(2),
        Id::Open => cfg::OPEN_ON_CLICK.load(Relaxed) as usize,
        Id::Page => cfg::START_PAGE.load(Relaxed) as usize,
        Id::Scroll => cfg::SCROLL_PAGES.load(Relaxed) as usize,
        Id::Beep => cfg::TIMER_BEEP.load(Relaxed) as usize,
        Id::Pop => cfg::TIMER_POPUP.load(Relaxed) as usize,
        Id::Size => cfg::SIZE.load(Relaxed) as usize,
        Id::Anim => cfg::SPEED.load(Relaxed) as usize,
        Id::AllDisp => cfg::ALL_DISPLAYS.load(Relaxed) as usize,
        Id::Dock => cfg::DOCK_FIXED.load(Relaxed) as usize,
        Id::Login => crate::startup::is_enabled() as usize,
    }
}

fn apply(id: Id, v: usize) {
    match id {
        Id::Tool => ai::set_tool(Tool::ALL[v.min(2)]),
        Id::Poll => ai::set_poll_mins(POLLS[v.min(3)]),
        Id::Login => crate::startup::set(v == 1),
        _ => {
            match id {
                Id::Open => cfg::OPEN_ON_CLICK.store(v == 1, Relaxed),
                Id::Page => cfg::START_PAGE.store(v as u8, Relaxed),
                Id::Scroll => cfg::SCROLL_PAGES.store(v == 1, Relaxed),
                Id::Beep => cfg::TIMER_BEEP.store(v == 1, Relaxed),
                Id::Pop => cfg::TIMER_POPUP.store(v == 1, Relaxed),
                Id::Size => cfg::SIZE.store(v as u8, Relaxed),
                Id::Anim => cfg::SPEED.store(v as u8, Relaxed),
                Id::AllDisp => cfg::ALL_DISPLAYS.store(v == 1, Relaxed),
                Id::Dock => cfg::DOCK_FIXED.store(v == 1, Relaxed),
                _ => {}
            }
            cfg::save();
            if id == Id::Dock {
                crate::dock::apply_mode();
            }
            if matches!(id, Id::Size | Id::AllDisp) {
                crate::island::refit();
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum H {
    Tab(usize),
    /// A choice: row, option.
    Opt(usize, usize),
    /// A switch row.
    Switch(usize),
}

struct Panel {
    hwnd: HWND,
    scale: f32,
    canvas: Canvas,
    text: Option<Rc<RefCell<TextRenderer>>>,
    logos: [Option<Pixmap>; 3],
    visible: bool,
    tab: usize,
    hover: Option<H>,
}

thread_local! {
    static PANEL: RefCell<Option<Panel>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Panel) -> R) -> Option<R> {
    PANEL.with(|p| p.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

fn tile_x(i: usize) -> f32 {
    PAD + (BODY_W - 2.0 * PAD) / 3.0 * (i as f32 + 0.5) - TILE / 2.0
}

/// Create the (hidden) pop-up window.
pub fn init(scale: f32) -> Result<()> {
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        let class = w!("MyWindowsAiPanel");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        RegisterClassW(&wc);
        let (cw, ch) = (((BODY_W + 2.0 * M) * scale).round() as i32, ((BODY_H + 2.0 * M) * scale).round() as i32);
        // Activatable (no NOACTIVATE) so it can notice when you click away.
        let hwnd = CreateWindowExW(WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW, class, w!("HalfMac settings"), WS_POPUP, 0, 0, cw, ch, None, None, hinst, None)?;
        crate::glass::exclude_from_capture(hwnd);
        let canvas = Canvas::new(hwnd, cw, ch)?;
        PANEL.with(|p| {
            *p.borrow_mut() = Some(Panel {
                hwnd,
                scale,
                canvas,
                text: crate::text::shared(),
                logos: ai::logo_bytes().map(crate::ui::decode_png),
                visible: false,
                tab: 0,
                hover: None,
            });
        });
    }
    Ok(())
}

pub fn hide() {
    if let Some(h) = with(|p| {
        p.visible = false;
        p.hwnd
    }) {
        unsafe {
            let _ = ShowWindow(h, SW_HIDE);
        }
    }
}

fn is_visible() -> bool {
    with(|p| p.visible).unwrap_or(false)
}

/// Open (or close) the pop-up under the island window `island`. `scale` is its display's scale,
/// `below` how far down (px, from the island window's top) the open pill reaches.
pub fn toggle(island: HWND, scale: f32, below: f32) {
    if is_visible() {
        hide();
        return;
    }
    if with(|_| ()).is_none() && init(scale).is_err() {
        return;
    }
    let Some(h) = with(|p| p.prepare(island, scale, below)) else { return };
    unsafe {
        let _ = ShowWindow(h, SW_SHOW);
        let _ = SetWindowPos(h, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
        let _ = SetForegroundWindow(h);
    }
}

impl Panel {
    /// Fit to the island's display, place under the island, draw. Returns the window to show.
    fn prepare(&mut self, island: HWND, scale: f32, below: f32) -> HWND {
        self.scale = scale;
        let s = scale;
        let (cw, ch) = (((BODY_W + 2.0 * M) * s).round() as i32, ((BODY_H + 2.0 * M) * s).round() as i32);
        unsafe {
            let _ = self.canvas.resize(cw, ch);
            let mut r = RECT::default();
            let _ = GetWindowRect(island, &mut r);
            let area = crate::ui::monitor_of_window(island).map(|m| m.rect).unwrap_or(RECT { left: r.left, top: 0, right: r.right, bottom: 4000 });
            // Centered under the island, kept on its display.
            let x = ((r.left + r.right) / 2 - cw / 2).clamp(area.left + 4, (area.right - cw - 4).max(area.left + 4));
            let y = r.top + (below + 8.0 * s - M * s).round() as i32;
            let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, x, y, cw, ch, SWP_NOACTIVATE | SWP_NOREDRAW);
        }
        self.visible = true;
        self.hover = None;
        self.render();
        self.hwnd
    }

    fn tab_rect(i: usize) -> (f32, f32) {
        let gap = 6.0;
        let w = (BODY_W - 2.0 * PAD - 2.0 * gap) / 3.0;
        (PAD + i as f32 * (w + gap), w)
    }

    fn hit(&self, px: i32, py: i32) -> Option<H> {
        let (lx, ly) = (px as f32 / self.scale - M, py as f32 / self.scale - M);
        for i in 0..3 {
            let (x, w) = Self::tab_rect(i);
            if lx >= x && lx <= x + w && ly >= TAB_Y && ly <= TAB_Y + TAB_H {
                return Some(H::Tab(i));
            }
        }
        let mut y = CONTENT_Y;
        for (ri, row) in rows(self.tab).iter().enumerate() {
            let h = row_h(row);
            match row {
                Row::Tiles => {
                    for i in 0..3 {
                        let x = tile_x(i);
                        if lx >= x - 8.0 && lx <= x + TILE + 8.0 && ly >= y && ly <= y + TILE + 28.0 {
                            return Some(H::Opt(ri, i));
                        }
                    }
                }
                Row::Seg(_, _, opts) => {
                    let (cy, n) = (y + 20.0, opts.len());
                    let w = (BODY_W - 2.0 * PAD) / n as f32;
                    if ly >= cy && ly <= cy + SEG_H && lx >= PAD && lx <= BODY_W - PAD {
                        return Some(H::Opt(ri, (((lx - PAD) / w) as usize).min(n - 1)));
                    }
                }
                Row::Toggle(..) => {
                    if ly >= y && ly <= y + h - 2.0 && lx >= PAD - 8.0 && lx <= BODY_W - PAD + 8.0 {
                        return Some(H::Switch(ri));
                    }
                }
            }
            y += h;
        }
        None
    }

    fn click(&mut self, h: H) {
        match h {
            H::Tab(i) => self.tab = i,
            H::Opt(ri, oi) => {
                if let Some(Row::Tiles) = rows(self.tab).get(ri) {
                    apply(Id::Tool, oi);
                } else if let Some(Row::Seg(id, ..)) = rows(self.tab).get(ri) {
                    apply(*id, oi);
                }
            }
            H::Switch(ri) => {
                if let Some(Row::Toggle(id, _)) = rows(self.tab).get(ri) {
                    apply(*id, 1 - value(*id).min(1));
                }
            }
        }
        self.hover = None;
        self.render();
    }

    fn render(&mut self) {
        let Some(mut pm) = self.canvas.take() else { return };
        let s = self.scale;
        let (wpx, hpx) = (self.canvas.w as f32, self.canvas.h as f32);
        let mut guard = self.text.as_ref().map(|t| t.borrow_mut());
        let mut c = Ctx { pm: &mut pm, text: guard.as_deref_mut(), logo: None, x: M * s, y: M * s, w: wpx, h: hpx, s, fade: 1.0, style: Default::default() };

        // Soft shadow, then the glass body (same smoky glass as the quick-settings panel).
        for i in 0..8 {
            let g = (8 - i) as f32 * 1.3;
            c.rrect(-g, 4.0 - g, BODY_W + 2.0 * g, BODY_H + 2.0 * g, 24.0 + g, [0, 0, 0, 7]);
        }
        let (bx, by) = c.pt(0.0, 0.0);
        if let Some(path) = rounded_rect(bx, by, BODY_W * s, BODY_H * s, 24.0 * s) {
            let mut clear = tiny_skia::Paint::default();
            clear.blend_mode = tiny_skia::BlendMode::Clear;
            clear.anti_alias = true;
            c.pm.fill_path(&path, &clear, tiny_skia::FillRule::Winding, tiny_skia::Transform::identity(), None);
            crate::glass::fill_glass(c.pm, &path, (bx, by, BODY_W * s, BODY_H * s), None, [24, 26, 36, 235], 70, true, s);
        }

        // Text with a soft dark shadow under it keeps it readable on any background.
        let stext = |c: &mut Ctx, t: &str, x: f32, base: f32, size: f32, alpha: f32, max_w: f32| {
            c.text(t, x, base + 0.9, size, [0, 0, 0], alpha * 0.55, max_w);
            c.text(t, x, base, size, [255, 255, 255], alpha, max_w);
        };

        // ---- tabs ----
        c.rrect(PAD - 3.0, TAB_Y - 3.0, BODY_W - 2.0 * PAD + 6.0, TAB_H + 6.0, (TAB_H + 6.0) / 2.0, [255, 255, 255, 24]);
        for (i, name) in TABS.iter().enumerate() {
            let (x, w) = Self::tab_rect(i);
            let on = i == self.tab;
            let hot = self.hover == Some(H::Tab(i));
            if on {
                c.rrect(x, TAB_Y, w, TAB_H, TAB_H / 2.0, [255, 255, 255, 215]);
            } else if hot {
                c.rrect(x, TAB_Y, w, TAB_H, TAB_H / 2.0, [255, 255, 255, 40]);
            }
            c.set_style(on, false);
            let tw = c.text_width(name, 12.0);
            if on {
                c.text(name, x + (w - tw) / 2.0, TAB_Y + 18.5, 12.0, [20, 22, 30], 1.0, w);
            } else {
                stext(&mut c, name, x + (w - tw) / 2.0, TAB_Y + 18.5, 12.0, 0.9, w);
            }
            c.set_style(false, false);
        }

        // ---- rows ----
        let mut y = CONTENT_Y;
        for (ri, row) in rows(self.tab).iter().enumerate() {
            match row {
                Row::Tiles => {
                    let current = ai::tool();
                    for (i, t) in Tool::ALL.iter().enumerate() {
                        let x = tile_x(i);
                        let hot = self.hover == Some(H::Opt(ri, i));
                        let selected = *t == current;
                        if selected {
                            c.rrect(x - 3.0, y - 3.0, TILE + 6.0, TILE + 6.0, 19.0, [255, 255, 255, 215]);
                        }
                        c.rrect(x, y, TILE, TILE, 16.0, [255, 255, 255, if hot { 52 } else { 34 }]);
                        let lift = if hot { 22 } else { 0 };
                        c.rrect(x, y, TILE, TILE, 16.0, [44 + lift, 47 + lift, 60 + lift, 255]);
                        if let Some(img) = &self.logos[i] {
                            c.image(img, x + 11.0, y + 11.0, 36.0, 1.0);
                        }
                        c.set_style(selected, false);
                        let tw = c.text_width(t.name(), 11.5);
                        stext(&mut c, t.name(), x + TILE / 2.0 - tw / 2.0, y + TILE + 19.0, 11.5, if selected { 1.0 } else { 0.8 }, 100.0);
                        c.set_style(false, false);
                    }
                }
                Row::Seg(id, label, opts) => {
                    stext(&mut c, label, PAD, y + 12.0, 11.5, 0.8, 230.0);
                    let (cy, n) = (y + 20.0, opts.len());
                    let w = (BODY_W - 2.0 * PAD) / n as f32;
                    c.rrect(PAD, cy, BODY_W - 2.0 * PAD, SEG_H, SEG_H / 2.0, [255, 255, 255, 30]);
                    let cur = value(*id);
                    for (oi, name) in opts.iter().enumerate() {
                        let x = PAD + oi as f32 * w;
                        let on = oi == cur;
                        let hot = self.hover == Some(H::Opt(ri, oi));
                        if on {
                            c.rrect(x + 2.0, cy + 2.0, w - 4.0, SEG_H - 4.0, (SEG_H - 4.0) / 2.0, BLUE);
                        } else if hot {
                            c.rrect(x + 2.0, cy + 2.0, w - 4.0, SEG_H - 4.0, (SEG_H - 4.0) / 2.0, [255, 255, 255, 36]);
                        }
                        c.set_style(on, false);
                        let tw = c.text_width(name, 11.5);
                        stext(&mut c, name, x + (w - tw) / 2.0, cy + 18.0, 11.5, 1.0, w);
                        c.set_style(false, false);
                    }
                }
                Row::Toggle(id, label) => {
                    let on = value(*id) == 1;
                    if self.hover == Some(H::Switch(ri)) {
                        c.rrect(PAD - 8.0, y, BODY_W - 2.0 * PAD + 16.0, 36.0, 12.0, [255, 255, 255, 22]);
                    }
                    stext(&mut c, label, PAD, y + 23.0, 12.5, 1.0, 190.0);
                    let (sx, sy) = (BODY_W - PAD - 38.0, y + 5.0);
                    c.rrect(sx, sy, 38.0, 24.0, 12.0, if on { BLUE } else { [255, 255, 255, 50] });
                    let kx = if on { sx + 38.0 - 22.0 } else { sx + 2.0 };
                    c.rrect(kx + 0.3, sy + 2.8, 20.0, 20.0, 10.0, [0, 0, 0, 40]);
                    c.rrect(kx, sy + 2.0, 20.0, 20.0, 10.0, [255, 255, 255, 255]);
                }
            }
            y += row_h(row);
        }

        drop(guard);
        self.canvas.present(pm);
    }
}

fn xy(lp: LPARAM) -> (i32, i32) {
    (lp.0 as i16 as i32, (lp.0 >> 16) as i16 as i32)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEMOVE => {
            let (mx, my) = xy(lp);
            with(|p| {
                let h = p.hit(mx, my);
                if h != p.hover {
                    p.hover = h;
                    p.render();
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (mx, my) = xy(lp);
            with(|p| {
                if let Some(h) = p.hit(mx, my) {
                    p.click(h);
                }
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
