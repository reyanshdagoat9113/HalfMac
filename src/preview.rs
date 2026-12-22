//! Window previews for the dock: hover an app that has open windows and a glass card with a live
//! picture of each window pops up above the dock. Click a picture to bring that window up.
//!
//! The pictures are DWM thumbnails: Windows itself draws them, live, straight from each window,
//! so HalfMac keeps no images in memory and does no drawing work while the card is open.
//! Two windows make the card:
//! - the **card** (layered, drawn with tiny-skia): glass, shadow, titles, hover highlight;
//! - the **thumbs** window (plain, on top of the card): it only exists where the pictures are
//!   (its shape is cut to the picture rectangles), because DWM can't draw into a layered window.
//!
//! Nothing here runs while the card is hidden.

use std::cell::RefCell;
use std::rc::Rc;

use windows::core::{w, Result};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::canvas::Canvas;
use crate::draw::rounded_rect;
use crate::text::TextRenderer;
use crate::ui::Ctx;

// Layout (dp).
const M: f32 = 14.0; // shadow margin around the card
const PAD: f32 = 12.0;
const GAP: f32 = 10.0;
const CELL_W: f32 = 188.0;
const THUMB_H: f32 = 112.0;
const TITLE_H: f32 = 26.0;
const R: f32 = 18.0;

struct Cell {
    hwnd: isize,
    title: String,
    /// The whole cell (title and picture), in canvas px.
    cell: [f32; 4],
    thumb: isize,
}

struct Pv {
    card: HWND,
    thumbs: HWND,
    canvas: Canvas,
    text: Option<Rc<RefCell<TextRenderer>>>,
    scale: f32,
    cells: Vec<Cell>,
    hover: Option<usize>,
    visible: bool,
    /// The card itself (without the shadow margin), screen px.
    rect: RECT,
    tracking: bool,
}

thread_local! {
    static PV: RefCell<Option<Pv>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Pv) -> R) -> Option<R> {
    PV.with(|p| p.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

fn init() -> Result<()> {
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        let cc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            lpszClassName: w!("MyWindowsPreviewCard"),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        RegisterClassW(&cc);
        let tc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            lpszClassName: w!("MyWindowsPreviewThumbs"),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            ..Default::default()
        };
        RegisterClassW(&tc);
        let ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        let card = CreateWindowExW(ex | WS_EX_LAYERED, w!("MyWindowsPreviewCard"), w!("HalfMac preview"), WS_POPUP, 0, 0, 10, 10, None, None, hinst, None)?;
        let thumbs = CreateWindowExW(ex, w!("MyWindowsPreviewThumbs"), w!("HalfMac preview pictures"), WS_POPUP, 0, 0, 10, 10, None, None, hinst, None)?;
        crate::glass::exclude_from_capture(card);
        crate::glass::exclude_from_capture(thumbs);
        let canvas = Canvas::new(card, 10, 10)?;
        PV.with(|p| {
            *p.borrow_mut() = Some(Pv {
                card,
                thumbs,
                canvas,
                text: crate::text::shared(),
                scale: 1.0,
                cells: Vec::new(),
                hover: None,
                visible: false,
                rect: RECT::default(),
                tracking: false,
            });
        });
    }
    Ok(())
}

/// Is the card on screen?
pub fn is_visible() -> bool {
    with(|p| p.visible).unwrap_or(false)
}

/// Is the mouse on the card (or the small gap between it and the dock)?
pub fn contains_cursor() -> bool {
    with(|p| unsafe {
        if !p.visible {
            return false;
        }
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_err() {
            return false;
        }
        let r = p.rect;
        let slop = (16.0 * p.scale) as i32;
        pt.x >= r.left && pt.x <= r.right && pt.y >= r.top && pt.y <= r.bottom + slop
    })
    .unwrap_or(false)
}

pub fn hide() {
    with(|p| p.hide());
}

/// Show the card for these windows (handle, title), centered on `anchor_x` with its bottom edge at
/// `bottom` (screen px), kept inside `area` (the display's rectangle).
pub fn show(wins: &[(isize, String)], anchor_x: i32, bottom: i32, area: RECT, scale: f32) {
    if wins.is_empty() {
        hide();
        return;
    }
    if with(|_| ()).is_none() && init().is_err() {
        return;
    }
    with(|p| p.show(wins, anchor_x, bottom, area, scale));
}

impl Pv {
    fn hide(&mut self) {
        if !self.visible {
            return;
        }
        self.visible = false;
        self.hover = None;
        unsafe {
            for c in self.cells.drain(..) {
                if c.thumb != 0 {
                    let _ = DwmUnregisterThumbnail(c.thumb);
                }
            }
            let _ = ShowWindow(self.thumbs, SW_HIDE);
            let _ = ShowWindow(self.card, SW_HIDE);
        }
    }

    fn show(&mut self, wins: &[(isize, String)], anchor_x: i32, bottom: i32, area: RECT, scale: f32) {
        // Start clean (the same app's windows may have changed since last time).
        let was = self.visible;
        self.visible = true;
        unsafe {
            for c in self.cells.drain(..) {
                if c.thumb != 0 {
                    let _ = DwmUnregisterThumbnail(c.thumb);
                }
            }
        }
        self.scale = scale;
        self.hover = None;
        let s = scale;
        let n = wins.len();
        let avail = ((area.right - area.left) as f32 / s - 2.0 * (M + 8.0) - 2.0 * PAD - GAP * (n as f32 - 1.0)) / n as f32;
        let cw = CELL_W.min(avail).max(96.0);
        let card_w = 2.0 * PAD + n as f32 * cw + GAP * (n as f32 - 1.0);
        let card_h = 2.0 * PAD + TITLE_H + THUMB_H;
        let (win_w, win_h) = (((card_w + 2.0 * M) * s).round() as i32, ((card_h + 2.0 * M) * s).round() as i32);

        let x = (anchor_x - win_w / 2).clamp(area.left + 4, (area.right - win_w - 4).max(area.left + 4));
        let y = bottom - ((card_h + M) * s).round() as i32;
        self.rect = RECT {
            left: x + (M * s) as i32,
            top: y + (M * s) as i32,
            right: x + win_w - (M * s) as i32,
            bottom: y + win_h - (M * s) as i32,
        };

        unsafe {
            let _ = self.canvas.resize(win_w, win_h);
            let _ = SetWindowPos(self.card, HWND_TOPMOST, x, y, win_w, win_h, SWP_NOACTIVATE | SWP_NOREDRAW);
            let _ = SetWindowPos(self.thumbs, HWND_TOPMOST, x, y, win_w, win_h, SWP_NOACTIVATE | SWP_NOREDRAW);

            let region = CreateRectRgn(0, 0, 0, 0);
            for (i, (h, title)) in wins.iter().enumerate() {
                let cx = (M + PAD + i as f32 * (cw + GAP)) * s;
                let cy = (M + PAD) * s;
                let cell = [cx, cy, cx + cw * s, cy + (TITLE_H + THUMB_H) * s];
                // The picture, fitted (keeping the window's shape) inside its slot.
                let slot = (cw * s, THUMB_H * s);
                let src = HWND(*h as *mut std::ffi::c_void);
                let mut thumb = 0isize;
                let mut pic = [0i32; 4];
                if let Ok(t) = DwmRegisterThumbnail(self.thumbs, src) {
                    if let Ok(sz) = DwmQueryThumbnailSourceSize(t) {
                        if sz.cx > 0 && sz.cy > 0 {
                            let k = (slot.0 / sz.cx as f32).min(slot.1 / sz.cy as f32).min(2.0);
                            let (pw, ph) = ((sz.cx as f32 * k).round(), (sz.cy as f32 * k).round());
                            let px = cell[0] + (slot.0 - pw) / 2.0;
                            let py = cell[1] + TITLE_H * s + (slot.1 - ph) / 2.0;
                            pic = [px as i32, py as i32, (px + pw) as i32, (py + ph) as i32];
                            let props = DWM_THUMBNAIL_PROPERTIES {
                                dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_OPACITY,
                                rcDestination: RECT { left: pic[0], top: pic[1], right: pic[2], bottom: pic[3] },
                                opacity: 255,
                                fVisible: BOOL(1),
                                ..Default::default()
                            };
                            if DwmUpdateThumbnailProperties(t, &props).is_ok() {
                                thumb = t;
                                let r = CreateRoundRectRgn(pic[0], pic[1], pic[2] + 1, pic[3] + 1, (10.0 * s) as i32, (10.0 * s) as i32);
                                let _ = CombineRgn(region, region, r, RGN_OR);
                                let _ = DeleteObject(r);
                            }
                        }
                    }
                    if thumb == 0 {
                        let _ = DwmUnregisterThumbnail(t);
                    }
                }
                self.cells.push(Cell { hwnd: *h, title: title.clone(), cell, thumb });
            }
            let _ = SetWindowRgn(self.thumbs, region, true); // the window now owns the region

            self.render();
            if !was {
                let _ = ShowWindow(self.card, SW_SHOWNOACTIVATE);
                let _ = ShowWindow(self.thumbs, SW_SHOWNOACTIVATE);
            }
            let _ = SetWindowPos(self.card, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            let _ = SetWindowPos(self.thumbs, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }

    fn hit(&self, x: i32, y: i32) -> Option<usize> {
        let (x, y) = (x as f32, y as f32);
        self.cells.iter().position(|c| x >= c.cell[0] && x <= c.cell[2] && y >= c.cell[1] && y <= c.cell[3])
    }

    fn render(&mut self) {
        let Some(mut pm) = self.canvas.take() else { return };
        let s = self.scale;
        let (wpx, hpx) = (self.canvas.w as f32, self.canvas.h as f32);
        let card_w = wpx / s - 2.0 * M;
        let card_h = hpx / s - 2.0 * M;
        let mut guard = self.text.as_ref().map(|t| t.borrow_mut());
        let mut c = Ctx { pm: &mut pm, text: guard.as_deref_mut(), logo: None, x: M * s, y: M * s, w: wpx, h: hpx, s, fade: 1.0, style: Default::default() };

        // Soft shadow, then the same smoky glass as the other pop-ups.
        for i in 0..8 {
            let g = (8 - i) as f32 * 1.3;
            c.rrect(-g, 4.0 - g, card_w + 2.0 * g, card_h + 2.0 * g, R + g, [0, 0, 0, 7]);
        }
        let (bx, by) = c.pt(0.0, 0.0);
        if let Some(path) = rounded_rect(bx, by, card_w * s, card_h * s, R * s) {
            let mut clear = tiny_skia::Paint::default();
            clear.blend_mode = tiny_skia::BlendMode::Clear;
            clear.anti_alias = true;
            c.pm.fill_path(&path, &clear, tiny_skia::FillRule::Winding, tiny_skia::Transform::identity(), None);
            crate::glass::fill_glass(c.pm, &path, (bx, by, card_w * s, card_h * s), None, [24, 26, 36, 235], 70, true, s);
        }

        let m = M * s;
        for (i, cell) in self.cells.iter().enumerate() {
            let (lx, ly) = ((cell.cell[0] - m) / s, (cell.cell[1] - m) / s);
            let cw = (cell.cell[2] - cell.cell[0]) / s;
            if self.hover == Some(i) {
                c.rrect(lx - 5.0, ly - 5.0, cw + 10.0, TITLE_H + THUMB_H + 10.0, 12.0, [255, 255, 255, 30]);
            }
            if cell.thumb == 0 {
                c.rrect(lx, ly + TITLE_H, cw, THUMB_H, 10.0, [255, 255, 255, 14]);
                c.set_style(false, false);
                c.text("Preview not available", lx + 14.0, ly + TITLE_H + THUMB_H / 2.0 + 4.0, 11.5, [170, 170, 178], 1.0, cw - 28.0);
            }
            c.set_style(true, false);
            c.text(&cell.title, lx + 2.0, ly + 16.0, 12.0, [0, 0, 0], 0.5, cw - 4.0);
            c.text(&cell.title, lx + 2.0, ly + 15.2, 12.0, [245, 245, 247], 1.0, cw - 4.0);
            c.set_style(false, false);
        }
        drop(guard);
        self.canvas.present(pm);
    }
}

fn title_of(h: isize) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetWindowTextW(HWND(h as *mut std::ffi::c_void), &mut buf) } as usize;
    let t = String::from_utf16_lossy(&buf[..n.min(255)]);
    if t.is_empty() { "(untitled)".into() } else { t }
}

/// Fresh titles for the windows of one app (the dock passes handles).
pub fn windows_with_titles(wins: &[isize]) -> Vec<(isize, String)> {
    wins.iter().map(|&h| (h, title_of(h))).collect()
}

fn xy(lp: LPARAM) -> (i32, i32) {
    (lp.0 as i16 as i32, (lp.0 >> 16) as i16 as i32)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEMOVE => {
            let (mx, my) = xy(lp);
            with(|p| {
                if !p.tracking {
                    let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                    let _ = TrackMouseEvent(&mut tme);
                    p.tracking = true;
                }
                let h = p.hit(mx, my);
                if h != p.hover {
                    p.hover = h;
                    p.render();
                }
            });
            LRESULT(0)
        }
        m if m == windows::Win32::UI::Controls::WM_MOUSELEAVE => {
            with(|p| {
                p.tracking = false;
                if p.hover.take().is_some() {
                    p.render();
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONUP | WM_MBUTTONUP => {
            let (mx, my) = xy(lp);
            let picked = with(|p| p.hit(mx, my).map(|i| p.cells[i].hwnd)).flatten();
            if let Some(h) = picked {
                let w = HWND(h as *mut std::ffi::c_void);
                if msg == WM_MBUTTONUP {
                    // Middle click closes that window.
                    let _ = PostMessageW(w, WM_CLOSE, WPARAM(0), LPARAM(0));
                } else {
                    if IsIconic(w).as_bool() {
                        let _ = ShowWindow(w, SW_RESTORE);
                    }
                    let _ = SetForegroundWindow(w);
                }
                hide();
            }
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
