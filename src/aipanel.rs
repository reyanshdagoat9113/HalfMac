//! AI settings pop-up: opened by the gear on the island's AI page. A glass card under the
//! island where you pick the tool (Claude, Codex, Antigravity), how often its limits are
//! re-read, and whether HalfMac starts at login.
//!
//! Like the quick-settings panel it only exists on screen while you use it: it closes when you
//! click anywhere else or press Esc, and costs nothing while hidden.

use std::cell::RefCell;
use std::rc::Rc;

use tiny_skia::Pixmap;
use windows::core::{w, Result};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::ai::{self, Tool};
use crate::canvas::Canvas;
use crate::draw::rounded_rect;
use crate::text::TextRenderer;
use crate::ui::Ctx;

// Layout (dp). The window is the body plus a margin that holds the soft shadow.
const M: f32 = 14.0;
const BODY_W: f32 = 280.0;
const BODY_H: f32 = 252.0;
const PAD: f32 = 20.0;
const TILE: f32 = 58.0;
const TILE_Y: f32 = 50.0;
const CHIP: (f32, f32, f32, f32) = (20.0, 166.0, 54.0, 28.0); // first x, y, w, h
const CHIP_STEP: f32 = 62.0;
const LOGIN_Y: f32 = 206.0;
const POLLS: [(u8, &str); 4] = [(2, "2 min"), (5, "5 min"), (10, "10 min"), (30, "30 min")];
const BLUE: [u8; 4] = [10, 132, 255, 255];

#[derive(Clone, Copy, PartialEq)]
enum H {
    Tool(usize),
    Poll(usize),
    Login,
}

struct Panel {
    hwnd: HWND,
    scale: f32,
    canvas: Canvas,
    text: Option<Rc<RefCell<TextRenderer>>>,
    logos: [Option<Pixmap>; 3],
    visible: bool,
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
        let hwnd = CreateWindowExW(WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW, class, w!("HalfMac AI settings"), WS_POPUP, 0, 0, cw, ch, None, None, hinst, None)?;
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

/// Open (or close) the pop-up under the island window `island` (drawn at `scale`).
pub fn toggle(island: HWND, scale: f32) {
    if is_visible() {
        hide();
        return;
    }
    if with(|_| ()).is_none() && init(scale).is_err() {
        return;
    }
    let Some(h) = with(|p| p.prepare(island, scale)) else { return };
    unsafe {
        let _ = ShowWindow(h, SW_SHOW);
        let _ = SetWindowPos(h, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
        let _ = SetForegroundWindow(h);
    }
}

impl Panel {
    /// Fit to the island's display, place under the island, draw. Returns the window to show.
    fn prepare(&mut self, island: HWND, scale: f32) -> HWND {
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
            let y = r.top + ((106.0 - M) * s).round() as i32;
            let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, x, y, cw, ch, SWP_NOACTIVATE | SWP_NOREDRAW);
        }
        self.visible = true;
        self.hover = None;
        self.render();
        self.hwnd
    }

    fn hit(&self, px: i32, py: i32) -> Option<H> {
        let (lx, ly) = (px as f32 / self.scale - M, py as f32 / self.scale - M);
        for i in 0..3 {
            let x = tile_x(i);
            if lx >= x - 8.0 && lx <= x + TILE + 8.0 && ly >= TILE_Y && ly <= TILE_Y + TILE + 28.0 {
                return Some(H::Tool(i));
            }
        }
        for i in 0..POLLS.len() {
            let x = CHIP.0 + i as f32 * CHIP_STEP;
            if lx >= x && lx <= x + CHIP.2 && ly >= CHIP.1 && ly <= CHIP.1 + CHIP.3 {
                return Some(H::Poll(i));
            }
        }
        if ly >= LOGIN_Y - 4.0 && ly <= LOGIN_Y + 38.0 && lx >= PAD - 6.0 && lx <= BODY_W - PAD + 6.0 {
            return Some(H::Login);
        }
        None
    }

    fn click(&mut self, h: H) {
        match h {
            H::Tool(i) => ai::set_tool(Tool::ALL[i]),
            H::Poll(i) => ai::set_poll_mins(POLLS[i].0),
            H::Login => crate::startup::set(!crate::startup::is_enabled()),
        }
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
            crate::glass::fill_glass(c.pm, &path, (bx, by, BODY_W * s, BODY_H * s), None, [28, 30, 40, 150], 70, true, s);
        }

        // Text with a soft dark shadow under it keeps it readable on any background.
        let stext = |c: &mut Ctx, t: &str, x: f32, base: f32, size: f32, alpha: f32, max_w: f32| {
            c.text(t, x, base + 0.9, size, [0, 0, 0], alpha * 0.55, max_w);
            c.text(t, x, base, size, [255, 255, 255], alpha, max_w);
        };

        // ---- title ----
        c.set_style(true, false);
        stext(&mut c, "AI settings", PAD, 32.0, 14.5, 1.0, 200.0);
        c.set_style(false, false);

        // ---- tool tiles ----
        let current = ai::tool();
        for (i, t) in Tool::ALL.iter().enumerate() {
            let x = tile_x(i);
            let hot = self.hover == Some(H::Tool(i));
            let selected = *t == current;
            if selected {
                c.rrect(x - 3.0, TILE_Y - 3.0, TILE + 6.0, TILE + 6.0, 19.0, [255, 255, 255, 215]);
            }
            let lift = if hot { 22 } else { 0 };
            c.rrect(x, TILE_Y, TILE, TILE, 16.0, [255, 255, 255, if hot { 52 } else { 34 }]);
            c.rrect(x, TILE_Y, TILE, TILE, 16.0, [30 + lift, 32 + lift, 44 + lift, 120]);
            if let Some(img) = &self.logos[i] {
                c.image(img, x + 11.0, TILE_Y + 11.0, 36.0, 1.0);
            }
            c.set_style(selected, false);
            let cx = x + TILE / 2.0;
            let tw = c.text_width(t.name(), 11.5);
            stext(&mut c, t.name(), cx - tw / 2.0, TILE_Y + TILE + 19.0, 11.5, if selected { 1.0 } else { 0.8 }, 100.0);
            c.set_style(false, false);
        }

        // ---- refresh interval ----
        stext(&mut c, "Refresh limits every", PAD, 156.0, 11.5, 0.8, 220.0);
        let mins = ai::poll_mins();
        for (i, (m, label)) in POLLS.iter().enumerate() {
            let x = CHIP.0 + i as f32 * CHIP_STEP;
            let on = *m == mins;
            let hot = self.hover == Some(H::Poll(i));
            c.rrect(x, CHIP.1, CHIP.2, CHIP.3, CHIP.3 / 2.0, if on { BLUE } else if hot { [255, 255, 255, 62] } else { [255, 255, 255, 36] });
            let tw = c.text_width(label, 12.0);
            c.set_style(on, false);
            stext(&mut c, label, x + (CHIP.2 - tw) / 2.0, CHIP.1 + 18.5, 12.0, 1.0, 60.0);
            c.set_style(false, false);
        }

        // ---- start at login ----
        let on = crate::startup::is_enabled();
        let hot = self.hover == Some(H::Login);
        if hot {
            c.rrect(PAD - 8.0, LOGIN_Y - 4.0, BODY_W - 2.0 * PAD + 16.0, 40.0, 14.0, [255, 255, 255, 22]);
        }
        stext(&mut c, "Start HalfMac at login", PAD, LOGIN_Y + 22.0, 13.0, 1.0, 190.0);
        let (sx, sy) = (BODY_W - PAD - 42.0, LOGIN_Y + 6.0);
        c.rrect(sx, sy, 42.0, 26.0, 13.0, if on { BLUE } else { [255, 255, 255, 50] });
        let kx = if on { sx + 42.0 - 24.0 } else { sx + 2.0 };
        c.rrect(kx + 0.3, sy + 2.9, 22.0, 22.0, 11.0, [0, 0, 0, 40]);
        c.rrect(kx, sy + 2.0, 22.0, 22.0, 11.0, [255, 255, 255, 255]);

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
