//! Dock: a floating glass bar of app icons at the bottom of the screen, like the macOS Dock.
//!
//! - It replaces the Windows taskbar: the taskbar is hidden and set to auto-hide (so it gives
//!   its screen space back), and the dock reserves a strip at the bottom instead.
//! - Only app icons: apps pinned to your old taskbar, plus anything else that is running.
//!   A dot under an icon means the app is open. No tray, clock or other taskbar extras.
//! - Icons grow near the mouse (magnification). Click to open the app or bring it forward.
//! - Light: no polling. Window open/close events (debounced) refresh the list, and it only
//!   redraws on mouse movement. Icons are loaded once and cached.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::size_of;
use std::rc::Rc;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};

use tiny_skia::{
    Color, FilterQuality, FillRule, GradientStop, IntSize, LinearGradient, Paint, Pixmap, PixmapPaint, Point,
    SpreadMode, Transform,
};
use windows::core::{w, Interface, Result, PCWSTR, PWSTR};
use windows::Win32::Foundation::{BOOL, CloseHandle, HWND, LPARAM, LRESULT, RECT, TRUE, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_NORMAL, WIN32_FIND_DATAW};
use windows::Win32::System::Com::{CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER, STGM_READ};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Controls::{IImageList, WM_MOUSELEAVE};
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::Shell::{
    IShellLinkW, SHAppBarMessage, SHGetFileInfoW, SHGetImageList, ShellExecuteW, ShellLink, ABE_BOTTOM, ABM_ACTIVATE,
    ABM_GETSTATE, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, ABM_SETSTATE, ABM_WINDOWPOSCHANGED, APPBARDATA,
    SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_SYSICONINDEX,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::canvas::Canvas;
use crate::draw::rounded_rect;
use crate::text::TextRenderer;
use crate::ui::Ctx;

// ---- look (dp) ----
const ICON: f32 = 52.0; // resting icon size
const GAP: f32 = 8.0;
const PADX: f32 = 14.0;
const PADY: f32 = 9.0;
const BODY_R: f32 = 24.0;
const HEAD: f32 = 64.0; // room above the dock for magnified icons and the name label
const BOTTOM: f32 = 10.0; // gap under the dock
const SIDE: f32 = 80.0; // extra width each side for magnification
const MAG: f32 = 0.6; // extra size at the mouse (0.6 = 60% bigger)
const REACH: f32 = 130.0; // how far the magnification spreads
const DH: f32 = ICON + 2.0 * PADY;

const WM_APPBAR: u32 = WM_APP + 5;
const TIMER_REFRESH: usize = 1;
const MAX_ICON_PX: u32 = 128;

static HWND_DOCK: AtomicIsize = AtomicIsize::new(0);
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

struct Item {
    /// What to launch and where the icon comes from (a .lnk or an .exe).
    path: String,
    exe_lower: String,
    name: String,
    wins: Vec<isize>,
}

struct Dock {
    hwnd: HWND,
    scale: f32,
    canvas: Canvas,
    text: Option<Rc<RefCell<TextRenderer>>>,
    items: Vec<Item>,
    icons: HashMap<String, Option<Pixmap>>,
    lnk_cache: HashMap<String, String>,
    seen: Vec<String>,
    mouse: Option<f32>, // x in px inside the window
    hover: Option<usize>,
    rects: Vec<[f32; 4]>,
    tracking: bool,
    hooks: Vec<HWINEVENTHOOK>,
    taskbar_state: usize,
    hidden: Vec<isize>,
    win_w_dp: f32,
}

thread_local! {
    static DOCK: RefCell<Option<Dock>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Dock) -> R) -> Option<R> {
    DOCK.with(|d| d.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

fn natural_w(n: usize) -> f32 {
    let n = n.max(1) as f32;
    n * ICON + (n - 1.0) * GAP + 2.0 * PADX
}

pub fn init() -> Result<()> {
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        let class = w!("MyWindowsDock");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        RegisterClassW(&wc);
        TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Ordering::Relaxed);

        let scale = GetDpiForSystem() as f32 / 96.0;
        let win_w_dp = natural_w(6) + 2.0 * SIDE;
        let (ww, wh) = ((win_w_dp * scale).round() as i32, ((HEAD + DH + BOTTOM) * scale).round() as i32);
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class,
            w!("my-windows dock"),
            WS_POPUP,
            0,
            0,
            ww,
            wh,
            None,
            None,
            hinst,
            None,
        )?;
        HWND_DOCK.store(hwnd.0 as isize, Ordering::Relaxed);
        crate::glass::exclude_from_capture(hwnd);
        let canvas = Canvas::new(hwnd, ww, wh)?;

        // Window opened / closed / shown / hidden (debounced), and focus changes.
        let hooks = vec![
            SetWinEventHook(0x8001, 0x8003, None, Some(on_event), 0, 0, WINEVENT_OUTOFCONTEXT),
            SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(on_event), 0, 0, WINEVENT_OUTOFCONTEXT),
        ];

        DOCK.with(|d| {
            *d.borrow_mut() = Some(Dock {
                hwnd,
                scale,
                canvas,
                text: crate::text::shared(),
                items: Vec::new(),
                icons: HashMap::new(),
                lnk_cache: HashMap::new(),
                seen: Vec::new(),
                mouse: None,
                hover: None,
                rects: Vec::new(),
                tracking: false,
                hooks,
                taskbar_state: 0,
                hidden: Vec::new(),
                win_w_dp,
            });
        });

        with(|d| {
            d.hide_taskbar();
            let mut abd = appbar_data(d.hwnd);
            abd.uCallbackMessage = WM_APPBAR;
            SHAppBarMessage(ABM_NEW, &mut abd);
            d.refresh();
        });
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    Ok(())
}

/// Give the taskbar back (call when the app quits).
pub fn shutdown() {
    with(|d| unsafe {
        let mut abd = appbar_data(d.hwnd);
        SHAppBarMessage(ABM_REMOVE, &mut abd);
        for h in d.hooks.drain(..) {
            let _ = UnhookWinEvent(h);
        }
        d.show_taskbar();
    });
}

fn appbar_data(hwnd: HWND) -> APPBARDATA {
    APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, hWnd: hwnd, uEdge: ABE_BOTTOM, ..Default::default() }
}

// ---------------------------------------------------------------- the Windows taskbar

unsafe extern "system" fn collect_taskbars(h: HWND, lp: LPARAM) -> BOOL {
    let mut class = [0u16; 40];
    let n = GetClassNameW(h, &mut class) as usize;
    if String::from_utf16_lossy(&class[..n]) == "Shell_SecondaryTrayWnd" {
        (*(lp.0 as *mut Vec<isize>)).push(h.0 as isize);
    }
    TRUE
}

fn taskbar_windows() -> Vec<isize> {
    let mut v: Vec<isize> = Vec::new();
    unsafe {
        if let Ok(h) = FindWindowW(w!("Shell_TrayWnd"), None) {
            v.push(h.0 as isize);
        }
        let _ = EnumWindows(Some(collect_taskbars), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

impl Dock {
    /// Auto-hide the taskbar (frees its screen space) and hide its window.
    fn hide_taskbar(&mut self) {
        unsafe {
            let wins = taskbar_windows();
            if let Some(&main) = wins.first() {
                let mut abd = APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, hWnd: HWND(main as *mut c_void), ..Default::default() };
                if self.taskbar_state == 0 {
                    self.taskbar_state = SHAppBarMessage(ABM_GETSTATE, &mut abd) | 0x8000_0000;
                }
                abd.lParam = LPARAM(((self.taskbar_state & 0xFF) | 1) as isize); // ABS_AUTOHIDE
                SHAppBarMessage(ABM_SETSTATE, &mut abd);
            }
            for &h in &wins {
                let _ = ShowWindow(HWND(h as *mut c_void), SW_HIDE);
            }
            self.hidden = wins;
        }
    }

    /// The taskbar sometimes pops back (focus, Explorer restart): hide it again.
    fn rehide_taskbar(&mut self) {
        unsafe {
            for h in taskbar_windows() {
                if IsWindowVisible(HWND(h as *mut c_void)).as_bool() {
                    let _ = ShowWindow(HWND(h as *mut c_void), SW_HIDE);
                }
            }
        }
    }

    fn show_taskbar(&mut self) {
        unsafe {
            if let Some(&main) = self.hidden.first() {
                let mut abd = APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, hWnd: HWND(main as *mut c_void), ..Default::default() };
                abd.lParam = LPARAM((self.taskbar_state & 0xFF) as isize);
                SHAppBarMessage(ABM_SETSTATE, &mut abd);
            }
            for &h in &self.hidden {
                let _ = ShowWindow(HWND(h as *mut c_void), SW_SHOWNA);
            }
        }
    }

    // ------------------------------------------------------------ items

    fn refresh(&mut self) {
        let wins = running_windows();
        let pinned = self.read_pinned();

        let mut items: Vec<Item> = Vec::new();
        for (lnk, exe_lower, name) in pinned {
            let ws: Vec<isize> = wins.iter().filter(|(e, _, _)| *e == exe_lower && !exe_lower.is_empty()).map(|(_, _, h)| *h).collect();
            items.push(Item { path: lnk, exe_lower, name, wins: ws });
        }
        // Running apps that aren't pinned, in a stable order.
        let mut extra: Vec<Item> = Vec::new();
        for (exe_lower, exe, hwnd) in &wins {
            if items.iter().any(|i| i.exe_lower == *exe_lower) {
                continue;
            }
            if let Some(it) = extra.iter_mut().find(|i| i.exe_lower == *exe_lower) {
                it.wins.push(*hwnd);
            } else {
                let stem = exe.rsplit('\\').next().unwrap_or("").trim_end_matches(".exe").trim_end_matches(".EXE");
                extra.push(Item { path: exe.clone(), exe_lower: exe_lower.clone(), name: titleize(stem), wins: vec![*hwnd] });
            }
        }
        for it in &extra {
            if !self.seen.contains(&it.exe_lower) {
                self.seen.push(it.exe_lower.clone());
            }
        }
        extra.sort_by_key(|it| self.seen.iter().position(|s| *s == it.exe_lower).unwrap_or(usize::MAX));
        items.extend(extra);

        for it in &items {
            if !self.icons.contains_key(&it.path) {
                self.icons.insert(it.path.clone(), load_icon(&it.path));
            }
        }
        self.items = items;
        self.relayout();
    }

    /// Resize and re-center the window for the current number of icons, then redraw.
    fn relayout(&mut self) {
        let s = self.scale;
        self.win_w_dp = natural_w(self.items.len()) + 2.0 * SIDE;
        unsafe {
            let (sw, sh) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
            let (ww, wh) = (((self.win_w_dp * s).round() as i32).min(sw), ((HEAD + DH + BOTTOM) * s).round() as i32);
            let _ = self.canvas.resize(ww, wh);

            // Reserve the strip at the bottom (the dock itself plus its gap).
            let reserve = ((DH + BOTTOM) * s).round() as i32;
            let mut abd = appbar_data(self.hwnd);
            abd.rc = RECT { left: 0, top: sh - reserve, right: sw, bottom: sh };
            SHAppBarMessage(ABM_QUERYPOS, &mut abd);
            abd.rc.top = abd.rc.bottom - reserve;
            SHAppBarMessage(ABM_SETPOS, &mut abd);
            let bottom = abd.rc.bottom;
            let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, (sw - ww) / 2, bottom - wh, ww, wh, SWP_NOACTIVATE);
        }
        self.render();
    }

    fn read_pinned(&mut self) -> Vec<(String, String, String)> {
        let mut out = Vec::new();
        let Ok(appdata) = std::env::var("APPDATA") else { return out };
        let dir = format!("{appdata}\\Microsoft\\Internet Explorer\\Quick Launch\\User Pinned\\TaskBar");
        let Ok(rd) = std::fs::read_dir(dir) else { return out };
        let mut files: Vec<String> = rd
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().map(|x| x.eq_ignore_ascii_case("lnk")).unwrap_or(false))
            .map(|p| p.to_string_lossy().to_string())
            .collect();
        files.sort_by_key(|f| f.to_lowercase());
        for f in files {
            let exe = match self.lnk_cache.get(&f) {
                Some(e) => e.clone(),
                None => {
                    let e = link_target(&f).unwrap_or_default().to_lowercase();
                    self.lnk_cache.insert(f.clone(), e.clone());
                    e
                }
            };
            let name = f.rsplit('\\').next().unwrap_or("").trim_end_matches(".lnk").to_string();
            out.push((f, exe, name));
        }
        out
    }

    // ------------------------------------------------------------ drawing

    fn render(&mut self) {
        let Some(mut pm) = self.canvas.take() else { return };
        let s = self.scale;
        let (wpx, hpx) = (self.canvas.w as f32, self.canvas.h as f32);
        let ww = wpx / s;
        let n = self.items.len();
        let mdp = self.mouse.map(|x| x / s);

        // Magnification: each icon grows by how close the mouse is to its resting center.
        let rest_left = (ww - natural_w(n)) / 2.0 + PADX;
        let scales: Vec<f32> = (0..n)
            .map(|i| match mdp {
                Some(m) => {
                    let cx = rest_left + i as f32 * (ICON + GAP) + ICON / 2.0;
                    let d = ((m - cx).abs() / REACH).min(1.0);
                    1.0 + MAG * 0.5 * (1.0 + (std::f32::consts::PI * d).cos())
                }
                None => 1.0,
            })
            .collect();
        let total = if n == 0 { natural_w(1) } else { scales.iter().map(|k| ICON * k).sum::<f32>() + (n as f32 - 1.0) * GAP + 2.0 * PADX };
        let left = (ww - total) / 2.0;

        let mut guard = self.text.as_ref().map(|t| t.borrow_mut());
        let mut c = Ctx { pm: &mut pm, text: guard.as_deref_mut(), logo: None, x: 0.0, y: 0.0, w: wpx, h: hpx, s, fade: 1.0, style: Default::default() };

        // Soft shadow under the dock, cut out where the glass is so the glass stays clear.
        for i in 0..9 {
            let g = (9 - i) as f32 * 1.5;
            c.rrect(left - g, HEAD + 5.0 - g, total + 2.0 * g, DH + 2.0 * g, BODY_R + g, [0, 0, 0, 6]);
        }
        let (bx, by, bw, bh) = (left * s, HEAD * s, total * s, DH * s);
        if let Some(path) = rounded_rect(bx, by, bw, bh, BODY_R * s) {
            let mut clear = Paint::default();
            clear.blend_mode = tiny_skia::BlendMode::Clear;
            clear.anti_alias = true;
            c.pm.fill_path(&path, &clear, FillRule::Winding, Transform::identity(), None);
            glass_body(c.pm, &path, bx, by, bw, bh, s);
        }

        // Icons, sitting on the bottom of the dock and growing upward.
        let mut rects = Vec::with_capacity(n);
        let mut x = left + PADX;
        let bottom = HEAD + DH - PADY;
        for (i, it) in self.items.iter().enumerate() {
            let size = ICON * scales[i];
            let top = bottom - size;
            let icon = self.icons.get(&it.path).and_then(|o| o.as_ref());
            draw_tile(&mut c, x, top, size, icon);
            if !it.wins.is_empty() {
                let dot = 4.2;
                c.rrect(x + size / 2.0 - dot / 2.0, HEAD + DH - 6.2, dot, dot, dot / 2.0, [255, 255, 255, 215]);
            }
            rects.push([x * s, top * s, (x + size) * s, (bottom) * s]);
            x += size + GAP;
        }

        // Name label above the hovered icon.
        if let Some(i) = self.hover {
            if let (Some(it), Some(r)) = (self.items.get(i), rects.get(i)) {
                c.set_style(true, false);
                let tw = c.text_width(&it.name, 12.5);
                let (lw, lh) = (tw + 22.0, 26.0);
                let cx = (r[0] + r[2]) / 2.0 / s;
                let lx = (cx - lw / 2.0).clamp(4.0, ww - lw - 4.0);
                let ly = (r[1] / s - lh - 8.0).max(2.0);
                c.rrect(lx, ly, lw, lh, 9.0, [28, 28, 34, 190]);
                c.text(&it.name, lx + 11.0, ly + 17.5, 12.5, [255, 255, 255], 1.0, tw + 8.0);
                c.set_style(false, false);
            }
        }

        // Click-through is per pixel; make sure the dock body always catches the mouse.
        let mut p = Paint::default();
        p.set_color_rgba8(0, 0, 0, 1);
        p.blend_mode = tiny_skia::BlendMode::DestinationOver;
        if let Some(path) = rounded_rect(bx, by, bw, bh, BODY_R * s) {
            c.pm.fill_path(&path, &p, FillRule::Winding, Transform::identity(), None);
        }

        drop(guard);
        self.rects = rects;
        self.canvas.present(pm);
    }

    fn hit(&self, px: f32, py: f32) -> Option<usize> {
        let s = self.scale;
        let body_top = HEAD * s;
        self.rects.iter().position(|r| {
            let half_gap = GAP * s / 2.0;
            px >= r[0] - half_gap && px <= r[2] + half_gap && py >= r[1].min(body_top) && py <= r[3] + PADY * s
        })
    }

    fn activate(&self, i: usize) {
        let Some(it) = self.items.get(i) else { return };
        unsafe {
            if let Some(&h) = it.wins.first() {
                let h = HWND(h as *mut c_void);
                if IsIconic(h).as_bool() {
                    let _ = ShowWindow(h, SW_RESTORE);
                }
                let _ = SetForegroundWindow(h);
            } else {
                let wide: Vec<u16> = it.path.encode_utf16().chain(std::iter::once(0)).collect();
                ShellExecuteW(None, w!("open"), PCWSTR(wide.as_ptr()), None, None, SW_SHOWNORMAL);
            }
        }
    }
}

/// The liquid glass body: almost clear, a soft sheen, a bright rounded outline, a specular
/// streak across the top and a faint bounce light at the bottom.
fn glass_body(pm: &mut Pixmap, path: &tiny_skia::Path, x: f32, y: f32, w: f32, h: f32, s: f32) {
    let id = Transform::identity();
    // Sheen: slightly brighter at the top, almost nothing at the bottom.
    fill_vgrad(pm, path, y, y + h, [255, 255, 255, 40], [225, 235, 255, 10]);
    // Specular streak along the top edge.
    if let Some(sh) = LinearGradient::new(
        Point::from_xy(x, y),
        Point::from_xy(x, y + h * 0.5),
        vec![GradientStop::new(0.0, Color::from_rgba8(255, 255, 255, 90)), GradientStop::new(1.0, Color::from_rgba8(255, 255, 255, 0))],
        SpreadMode::Pad,
        id,
    ) {
        let mut p = Paint::default();
        p.anti_alias = true;
        p.shader = sh;
        pm.fill_path(path, &p, FillRule::Winding, id, None);
    }
    // Bounce light inside the bottom edge.
    if let Some(sh) = LinearGradient::new(
        Point::from_xy(x, y + h),
        Point::from_xy(x, y + h * 0.62),
        vec![GradientStop::new(0.0, Color::from_rgba8(210, 225, 255, 38)), GradientStop::new(1.0, Color::from_rgba8(210, 225, 255, 0))],
        SpreadMode::Pad,
        id,
    ) {
        let mut p = Paint::default();
        p.anti_alias = true;
        p.shader = sh;
        pm.fill_path(path, &p, FillRule::Winding, id, None);
    }
    // Outline: bright at the top-left, fading, with a glint at the bottom-right.
    if let Some(sh) = LinearGradient::new(
        Point::from_xy(x, y),
        Point::from_xy(x + w, y + h),
        vec![
            GradientStop::new(0.0, Color::from_rgba8(255, 255, 255, 235)),
            GradientStop::new(0.35, Color::from_rgba8(255, 255, 255, 120)),
            GradientStop::new(0.7, Color::from_rgba8(255, 255, 255, 110)),
            GradientStop::new(1.0, Color::from_rgba8(255, 255, 255, 215)),
        ],
        SpreadMode::Pad,
        id,
    ) {
        let mut p = Paint::default();
        p.anti_alias = true;
        p.shader = sh;
        let stroke = tiny_skia::Stroke { width: (1.5 * s).max(1.0), ..Default::default() };
        pm.stroke_path(path, &p, &stroke, id, None);
    }
}

fn fill_vgrad(pm: &mut Pixmap, path: &tiny_skia::Path, y0: f32, y1: f32, a: [u8; 4], b: [u8; 4]) {
    if let Some(sh) = LinearGradient::new(
        Point::from_xy(0.0, y0),
        Point::from_xy(0.0, y1),
        vec![
            GradientStop::new(0.0, Color::from_rgba8(a[0], a[1], a[2], a[3])),
            GradientStop::new(1.0, Color::from_rgba8(b[0], b[1], b[2], b[3])),
        ],
        SpreadMode::Pad,
        Transform::identity(),
    ) {
        let mut p = Paint::default();
        p.anti_alias = true;
        p.shader = sh;
        pm.fill_path(path, &p, FillRule::Winding, Transform::identity(), None);
    }
}

/// One Mac-style app icon: a rounded-square tile with a soft shadow and gloss, the app's
/// own icon on top.
fn draw_tile(c: &mut Ctx, x: f32, y: f32, size: f32, icon: Option<&Pixmap>) {
    let s = c.s;
    let r = size * 0.225;
    c.rrect(x + size * 0.03, y + size * 0.07, size * 0.94, size * 0.96, r, [0, 0, 0, 55]);
    let (px, py, pw) = (x * s, y * s, size * s);
    if let Some(path) = rounded_rect(px, py, pw, pw, r * s) {
        fill_vgrad(c.pm, &path, py, py + pw, [255, 255, 255, 250], [214, 220, 232, 250]);
        if let Some(ic) = icon {
            let inner = pw * 0.76;
            let k = inner / ic.width() as f32;
            let (ix, iy) = (px + (pw - inner) / 2.0, py + (pw - inner) / 2.0);
            c.pm.draw_pixmap(
                0,
                0,
                ic.as_ref(),
                &PixmapPaint { quality: FilterQuality::Bilinear, ..Default::default() },
                Transform::from_scale(k, k).post_translate(ix, iy),
                None,
            );
        }
        // Gloss on the upper half and a hairline edge.
        if let Some(sh) = LinearGradient::new(
            Point::from_xy(0.0, py),
            Point::from_xy(0.0, py + pw * 0.55),
            vec![GradientStop::new(0.0, Color::from_rgba8(255, 255, 255, 70)), GradientStop::new(1.0, Color::from_rgba8(255, 255, 255, 0))],
            SpreadMode::Pad,
            Transform::identity(),
        ) {
            let mut p = Paint::default();
            p.anti_alias = true;
            p.shader = sh;
            c.pm.fill_path(&path, &p, FillRule::Winding, Transform::identity(), None);
        }
        let mut sp = Paint::default();
        sp.set_color_rgba8(255, 255, 255, 120);
        sp.anti_alias = true;
        let stroke = tiny_skia::Stroke { width: s.max(1.0), ..Default::default() };
        c.pm.stroke_path(&path, &sp, &stroke, Transform::identity(), None);
    }
}

fn titleize(stem: &str) -> String {
    let s = stem.replace(['-', '_'], " ");
    let mut ch = s.chars();
    ch.next().map(|f| f.to_uppercase().collect::<String>() + ch.as_str()).unwrap_or(s)
}

// ---------------------------------------------------------------- running windows

struct Collect {
    out: Vec<(String, String, isize)>, // (exe lowercase, exe, hwnd)
    me: u32,
}

unsafe extern "system" fn collect_windows(h: HWND, lp: LPARAM) -> BOOL {
    let col = &mut *(lp.0 as *mut Collect);
    if !IsWindowVisible(h).as_bool() || GetWindowTextLengthW(h) == 0 {
        return TRUE;
    }
    if GetWindow(h, GW_OWNER).map(|o| !o.0.is_null()).unwrap_or(false) {
        return TRUE;
    }
    let ex = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
    if ex & WS_EX_TOOLWINDOW.0 != 0 && ex & WS_EX_APPWINDOW.0 == 0 {
        return TRUE;
    }
    let mut cloaked = 0u32;
    if DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut c_void, 4).is_ok() && cloaked != 0 {
        return TRUE;
    }
    let mut class = [0u16; 40];
    let n = GetClassNameW(h, &mut class) as usize;
    if matches!(String::from_utf16_lossy(&class[..n]).as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd") {
        return TRUE;
    }
    let mut pid = 0u32;
    GetWindowThreadProcessId(h, Some(&mut pid));
    if pid == col.me {
        return TRUE;
    }
    if let Ok(proc) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
        let mut buf = [0u16; 520];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(proc, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(proc);
        if ok {
            let exe = String::from_utf16_lossy(&buf[..len as usize]);
            let lower = exe.to_lowercase();
            // Store apps live inside this host: can't tell them apart, so leave them out.
            if lower.ends_with("applicationframehost.exe") {
                return TRUE;
            }
            col.out.push((lower, exe, h.0 as isize));
        }
    }
    TRUE
}

fn running_windows() -> Vec<(String, String, isize)> {
    let mut col = Collect { out: Vec::new(), me: unsafe { GetCurrentProcessId() } };
    unsafe {
        let _ = EnumWindows(Some(collect_windows), LPARAM(&mut col as *mut _ as isize));
    }
    col.out
}

// ---------------------------------------------------------------- icons

/// Where a .lnk points (None for Store apps and the like).
fn link_target(lnk: &str) -> Option<String> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let file: IPersistFile = link.cast().ok()?;
        let wide: Vec<u16> = lnk.encode_utf16().chain(std::iter::once(0)).collect();
        file.Load(PCWSTR(wide.as_ptr()), STGM_READ).ok()?;
        let mut buf = [0u16; 520];
        let mut fd = WIN32_FIND_DATAW::default();
        link.GetPath(&mut buf, &mut fd, 0).ok()?;
        let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..n]);
        (!s.is_empty()).then_some(s)
    }
}

/// The app's icon, as big as Windows has it (up to 256 px), shrunk to at most 128 px.
fn load_icon(path: &str) -> Option<Pixmap> {
    unsafe {
        let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let mut sfi = SHFILEINFOW::default();
        let hicon = {
            let ok = SHGetFileInfoW(PCWSTR(wide.as_ptr()), FILE_ATTRIBUTE_NORMAL, Some(&mut sfi), size_of::<SHFILEINFOW>() as u32, SHGFI_SYSICONINDEX);
            let jumbo = if ok != 0 { SHGetImageList::<IImageList>(4).ok().and_then(|l| l.GetIcon(sfi.iIcon, 1).ok()) } else { None };
            match jumbo {
                Some(h) => h,
                None => {
                    let mut fb = SHFILEINFOW::default();
                    SHGetFileInfoW(PCWSTR(wide.as_ptr()), FILE_ATTRIBUTE_NORMAL, Some(&mut fb), size_of::<SHFILEINFOW>() as u32, SHGFI_ICON | SHGFI_LARGEICON);
                    fb.hIcon
                }
            }
        };
        if hicon.is_invalid() {
            return None;
        }
        let r = hicon_to_pixmap(hicon);
        let _ = DestroyIcon(hicon);
        let pm = r?;
        if pm.width() > MAX_ICON_PX {
            let mut small = Pixmap::new(MAX_ICON_PX, MAX_ICON_PX)?;
            let k = MAX_ICON_PX as f32 / pm.width() as f32;
            small.draw_pixmap(0, 0, pm.as_ref(), &PixmapPaint { quality: FilterQuality::Bilinear, ..Default::default() }, Transform::from_scale(k, k), None);
            return Some(small);
        }
        Some(pm)
    }
}

unsafe fn hicon_to_pixmap(hicon: HICON) -> Option<Pixmap> {
    let mut ii = ICONINFO::default();
    GetIconInfo(hicon, &mut ii).ok()?;
    let result = (|| {
        if ii.hbmColor.is_invalid() {
            return None;
        }
        let mut bm = BITMAP::default();
        GetObjectW(ii.hbmColor, size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut c_void));
        let (w, h) = (bm.bmWidth, bm.bmHeight);
        if w <= 0 || h <= 0 {
            return None;
        }
        let dc = GetDC(None);
        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() },
            ..Default::default()
        };
        let n = (w * h) as usize;
        let mut buf = vec![0u8; n * 4];
        GetDIBits(dc, ii.hbmColor, 0, h as u32, Some(buf.as_mut_ptr() as *mut c_void), &mut bmi, DIB_RGB_COLORS);
        if buf.chunks_exact(4).all(|p| p[3] == 0) {
            // Old-style icon: transparency lives in the mask.
            let mut mask = vec![0u8; n * 4];
            let mut mi = bmi;
            GetDIBits(dc, ii.hbmMask, 0, h as u32, Some(mask.as_mut_ptr() as *mut c_void), &mut mi, DIB_RGB_COLORS);
            for (p, m) in buf.chunks_exact_mut(4).zip(mask.chunks_exact(4)) {
                p[3] = if m[0] == 0 { 255 } else { 0 };
            }
        }
        ReleaseDC(None, dc);
        // BGRA (straight) to premultiplied RGBA.
        for p in buf.chunks_exact_mut(4) {
            let a = p[3] as u32;
            let (b, g, r) = (p[0] as u32, p[1] as u32, p[2] as u32);
            p[0] = (r * a / 255) as u8;
            p[1] = (g * a / 255) as u8;
            p[2] = (b * a / 255) as u8;
        }
        Pixmap::from_vec(buf, IntSize::from_wh(w as u32, h as u32)?)
    })();
    let _ = DeleteObject(ii.hbmColor);
    let _ = DeleteObject(ii.hbmMask);
    result
}

// ---------------------------------------------------------------- events

unsafe extern "system" fn on_event(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if hwnd.0.is_null() || id_object != 0 || id_child != 0 {
        return;
    }
    if event == EVENT_SYSTEM_FOREGROUND {
        with(|d| d.rehide_taskbar());
    }
    // Wait for things to settle (a window opening fires several events), then refresh once.
    let dock = HWND(HWND_DOCK.load(Ordering::Relaxed) as *mut c_void);
    SetTimer(dock, TIMER_REFRESH, 250, None);
}

fn xy(lp: LPARAM) -> (i32, i32) {
    (lp.0 as i16 as i32, (lp.0 >> 16) as i16 as i32)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEMOVE => {
            let (mx, my) = xy(lp);
            with(|d| {
                if !d.tracking {
                    let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                    let _ = TrackMouseEvent(&mut tme);
                    d.tracking = true;
                }
                d.mouse = Some(mx as f32);
                d.hover = d.hit(mx as f32, my as f32);
                d.render();
                // After growing, the icon under the mouse may have changed.
                d.hover = d.hit(mx as f32, my as f32);
            });
            LRESULT(0)
        }
        m if m == WM_MOUSELEAVE => {
            with(|d| {
                d.tracking = false;
                d.mouse = None;
                d.hover = None;
                d.render();
            });
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (mx, my) = xy(lp);
            with(|d| {
                if let Some(i) = d.hit(mx as f32, my as f32) {
                    d.activate(i);
                }
            });
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_TIMER => {
            if wp.0 == TIMER_REFRESH {
                let _ = KillTimer(hwnd, TIMER_REFRESH);
                with(|d| {
                    d.refresh();
                });
            }
            LRESULT(0)
        }
        WM_DISPLAYCHANGE => {
            with(|d| d.relayout());
            LRESULT(0)
        }
        WM_APPBAR => {
            match wp.0 {
                1 => {
                    with(|d| d.relayout());
                }
                2 => {
                    let fullscreen = lp.0 != 0;
                    let _ = ShowWindow(hwnd, if fullscreen { SW_HIDE } else { SW_SHOWNOACTIVATE });
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            let mut abd = appbar_data(hwnd);
            SHAppBarMessage(ABM_ACTIVATE, &mut abd);
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        WM_WINDOWPOSCHANGED => {
            let mut abd = appbar_data(hwnd);
            SHAppBarMessage(ABM_WINDOWPOSCHANGED, &mut abd);
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        m if m != 0 && m == TASKBAR_CREATED.load(Ordering::Relaxed) => {
            // Explorer restarted and made a fresh taskbar.
            with(|d| d.hide_taskbar());
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
