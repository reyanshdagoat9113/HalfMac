//! The dock's right-click menu: a glass card in the same liquid-glass look as the other pop-ups
//! (blurred backdrop, soft shadow, bright rim, rounded highlight under the hovered row).
//! It runs its own small message loop, like a native menu, and returns the chosen command id.

use std::cell::RefCell;
use std::rc::Rc;

use tiny_skia::PathBuilder;
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, VK_DOWN, VK_ESCAPE, VK_RETURN, VK_UP};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::canvas::Canvas;
use crate::draw::rounded_rect;
use crate::text::TextRenderer;
use crate::ui::Ctx;

const M: f32 = 14.0; // shadow margin
const PAD: f32 = 8.0;
const ROW_H: f32 = 30.0;
const SEP_H: f32 = 9.0;
const R: f32 = 18.0;
const CHECK_W: f32 = 22.0;

struct Row {
    id: usize,
    text: String,
    checked: bool,
    /// Top and height inside the card (dp).
    y: f32,
    h: f32,
}

struct Menu {
    canvas: Canvas,
    text: Option<Rc<RefCell<TextRenderer>>>,
    scale: f32,
    rows: Vec<Row>,
    card_w: f32,
    card_h: f32,
    hover: Option<usize>,
    done: bool,
    result: usize,
}

thread_local! {
    static MENU: RefCell<Option<Menu>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Menu) -> R) -> Option<R> {
    MENU.with(|m| m.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

/// Show the menu above the mouse and wait for a choice. Returns the command id (0 = none).
pub unsafe fn show(entries: &[(usize, String, bool)], scale: f32) -> usize {
    let Ok(hinst) = GetModuleHandleW(None) else { return 0 };
    let class = w!("MyWindowsMenu");
    let wc = WNDCLASSW {
        lpfnWndProc: Some(wndproc),
        hInstance: hinst.into(),
        lpszClassName: class,
        hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
        ..Default::default()
    };
    RegisterClassW(&wc);
    let Ok(hwnd) = CreateWindowExW(WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW, class, w!("HalfMac menu"), WS_POPUP, 0, 0, 10, 10, None, None, hinst, None) else {
        return 0;
    };
    crate::glass::exclude_from_capture(hwnd);
    let Ok(canvas) = Canvas::new(hwnd, 10, 10) else {
        let _ = DestroyWindow(hwnd);
        return 0;
    };
    let mut m = Menu { canvas, text: crate::text::shared(), scale, rows: Vec::new(), card_w: 0.0, card_h: 0.0, hover: None, done: false, result: 0 };
    m.layout(entries);

    let mut cur = POINT::default();
    let _ = GetCursorPos(&mut cur);
    let area = crate::ui::monitors()
        .into_iter()
        .map(|mo| mo.rect)
        .find(|r| cur.x >= r.left && cur.x < r.right && cur.y >= r.top && cur.y < r.bottom)
        .unwrap_or(RECT { left: 0, top: 0, right: 4000, bottom: 4000 });
    let s = scale;
    let (win_w, win_h) = (((m.card_w + 2.0 * M) * s).round() as i32, ((m.card_h + 2.0 * M) * s).round() as i32);
    let x = (cur.x - win_w / 2).clamp(area.left + 4, (area.right - win_w - 4).max(area.left + 4));
    let mut y = cur.y - win_h + (M * s) as i32 - (10.0 * s) as i32; // above the mouse
    if y < area.top + 4 {
        y = (cur.y - (M * s) as i32 + (10.0 * s) as i32).min(area.bottom - win_h - 4); // or below it
    }
    let _ = m.canvas.resize(win_w, win_h);
    let _ = SetWindowPos(hwnd, HWND_TOPMOST, x, y, win_w, win_h, SWP_NOACTIVATE);
    m.render();
    MENU.with(|c| *c.borrow_mut() = Some(m));

    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    let _ = SetForegroundWindow(hwnd);
    let _ = SetCapture(hwnd);

    // Our own message loop, until a row is picked or the menu is dismissed.
    let mut msg = MSG::default();
    loop {
        if with(|m| m.done).unwrap_or(true) {
            break;
        }
        let r = GetMessageW(&mut msg, None, 0, 0);
        if r.0 <= 0 {
            if r.0 == 0 {
                PostQuitMessage(msg.wParam.0 as i32); // not ours to swallow
            }
            break;
        }
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
    let _ = ReleaseCapture();
    let result = with(|m| m.result).unwrap_or(0);
    MENU.with(|c| *c.borrow_mut() = None);
    let _ = DestroyWindow(hwnd);
    result
}

impl Menu {
    fn layout(&mut self, entries: &[(usize, String, bool)]) {
        let mut pm = tiny_skia::Pixmap::new(1, 1).unwrap();
        let mut guard = self.text.as_ref().map(|t| t.borrow_mut());
        let mut c = Ctx { pm: &mut pm, text: guard.as_deref_mut(), logo: None, x: 0.0, y: 0.0, w: 1.0, h: 1.0, s: self.scale, fade: 1.0, style: Default::default() };
        let mut widest = 0.0f32;
        let mut y = PAD;
        for (id, text, checked) in entries {
            if *id == 0 {
                self.rows.push(Row { id: 0, text: String::new(), checked: false, y, h: SEP_H });
                y += SEP_H;
                continue;
            }
            let t = text.replace("&&", "&");
            widest = widest.max(c.text_width(&t, 13.0));
            self.rows.push(Row { id: *id, text: t, checked: *checked, y, h: ROW_H });
            y += ROW_H;
        }
        drop(guard);
        self.card_w = (widest + 2.0 * PAD + CHECK_W + 22.0).clamp(190.0, 360.0);
        self.card_h = y + PAD;
    }

    fn hit(&self, px: i32, py: i32) -> Option<usize> {
        let s = self.scale;
        let (lx, ly) = (px as f32 / s - M, py as f32 / s - M);
        if lx < 0.0 || lx > self.card_w {
            return None;
        }
        self.rows.iter().position(|r| r.id != 0 && ly >= r.y && ly < r.y + r.h)
    }

    fn render(&mut self) {
        let Some(mut pm) = self.canvas.take() else { return };
        let s = self.scale;
        let (wpx, hpx) = (self.canvas.w as f32, self.canvas.h as f32);
        let mut guard = self.text.as_ref().map(|t| t.borrow_mut());
        let mut c = Ctx { pm: &mut pm, text: guard.as_deref_mut(), logo: None, x: M * s, y: M * s, w: wpx, h: hpx, s, fade: 1.0, style: Default::default() };
        let (cw, ch) = (self.card_w, self.card_h);

        // Soft shadow, then the glass.
        for i in 0..9 {
            let g = (9 - i) as f32 * 1.4;
            c.rrect(-g, 5.0 - g, cw + 2.0 * g, ch + 2.0 * g, R + g, [0, 0, 0, 7]);
        }
        let (bx, by) = c.pt(0.0, 0.0);
        if let Some(path) = rounded_rect(bx, by, cw * s, ch * s, R * s) {
            let mut clear = tiny_skia::Paint::default();
            clear.blend_mode = tiny_skia::BlendMode::Clear;
            clear.anti_alias = true;
            c.pm.fill_path(&path, &clear, tiny_skia::FillRule::Winding, tiny_skia::Transform::identity(), None);
            crate::glass::fill_glass(c.pm, &path, (bx, by, cw * s, ch * s), None, [34, 38, 52, 175], 80, true, s);
        }
        // Liquid sheen: a lighter wash over the top, and a bright rim that fades toward the bottom.
        c.rrect(1.0, 1.0, cw - 2.0, ch * 0.42, R - 1.0, [255, 255, 255, 13]);
        let (rx, ry) = c.pt(0.5, 0.5);
        if let Some(p) = rounded_rect(rx, ry, (cw - 1.0) * s, (ch - 1.0) * s, (R - 0.5) * s) {
            c.stroke(&p, 1.1, [255, 255, 255, 62], false);
        }
        let (tx, ty) = c.pt(R * 0.8, 0.9);
        let mut pb = PathBuilder::new();
        pb.move_to(tx, ty);
        pb.line_to(tx + (cw - R * 1.6) * s, ty);
        if let Some(p) = pb.finish() {
            c.stroke(&p, 1.0, [255, 255, 255, 70], false);
        }

        for (i, r) in self.rows.iter().enumerate() {
            if r.id == 0 {
                c.rrect(PAD + 8.0, r.y + SEP_H / 2.0 - 0.5, cw - 2.0 * PAD - 16.0, 1.0, 0.5, [255, 255, 255, 34]);
                continue;
            }
            if self.hover == Some(i) {
                c.rrect(PAD - 2.0, r.y + 1.0, cw - 2.0 * (PAD - 2.0), r.h - 2.0, 11.0, [255, 255, 255, 40]);
                let (hx, hy) = c.pt(PAD - 1.5, r.y + 1.5);
                if let Some(p) = rounded_rect(hx, hy, (cw - 2.0 * (PAD - 1.5)) * s, (r.h - 3.0) * s, 10.5 * s) {
                    c.stroke(&p, 0.8, [255, 255, 255, 38], false);
                }
            }
            if r.checked {
                let (kx, ky) = c.pt(PAD + 8.0, r.y + r.h / 2.0 + 0.5);
                let mut pb = PathBuilder::new();
                pb.move_to(kx, ky);
                pb.line_to(kx + 3.0 * s, ky + 3.2 * s);
                pb.line_to(kx + 8.5 * s, ky - 3.6 * s);
                if let Some(p) = pb.finish() {
                    c.stroke(&p, 1.7, [255, 255, 255, 235], false);
                }
            }
            c.set_style(false, false);
            c.text(&r.text, PAD + CHECK_W + 4.0, r.y + r.h / 2.0 + 4.6, 13.0, [250, 250, 252], 1.0, cw - 2.0 * PAD - CHECK_W - 10.0);
        }
        drop(guard);
        self.canvas.present(pm);
    }

    fn pick(&mut self, i: Option<usize>) {
        if let Some(r) = i.and_then(|i| self.rows.get(i)) {
            self.result = r.id;
        }
        self.done = true;
    }

    /// Move the highlight with the arrow keys (skipping dividers).
    fn step(&mut self, down: bool) {
        let n = self.rows.len();
        if n == 0 {
            return;
        }
        let mut i = self.hover.map(|h| if down { h + 1 } else { h + n - 1 }).unwrap_or(if down { 0 } else { n - 1 });
        for _ in 0..n {
            i %= n;
            if self.rows[i].id != 0 {
                break;
            }
            i = if down { i + 1 } else { i + n - 1 };
        }
        self.hover = Some(i % n);
        self.render();
    }
}

fn xy(lp: LPARAM) -> (i32, i32) {
    (lp.0 as i16 as i32, (lp.0 >> 16) as i16 as i32)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEMOVE => {
            let (mx, my) = xy(lp);
            with(|m| {
                let h = m.hit(mx, my);
                if h != m.hover {
                    m.hover = h;
                    m.render();
                }
            });
            LRESULT(0)
        }
        // A click outside the card (the mouse is captured, so we still hear it) closes the menu.
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
            let (mx, my) = xy(lp);
            with(|m| {
                let (w, h) = (m.canvas.w, m.canvas.h);
                if mx < 0 || my < 0 || mx >= w || my >= h || (m.hit(mx, my).is_none() && !m.inside_card(mx, my)) {
                    m.done = true;
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONUP | WM_RBUTTONUP => {
            let (mx, my) = xy(lp);
            with(|m| {
                if let Some(i) = m.hit(mx, my) {
                    m.pick(Some(i));
                }
            });
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let k = wp.0 as u16;
            with(|m| {
                if k == VK_ESCAPE.0 {
                    m.done = true;
                } else if k == VK_DOWN.0 {
                    m.step(true);
                } else if k == VK_UP.0 {
                    m.step(false);
                } else if k == VK_RETURN.0 {
                    let h = m.hover;
                    m.pick(h);
                }
            });
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if (wp.0 & 0xFFFF) == 0 {
                with(|m| m.done = true);
            }
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

impl Menu {
    fn inside_card(&self, px: i32, py: i32) -> bool {
        let s = self.scale;
        let (lx, ly) = (px as f32 / s - M, py as f32 / s - M);
        lx >= 0.0 && lx <= self.card_w && ly >= 0.0 && ly <= self.card_h
    }
}
