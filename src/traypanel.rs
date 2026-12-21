//! Tray drop-down: the apps that have a notification-area icon, shown in a small glass card
//! right below the chevron in the top bar.
//!
//! Windows has no public way to draw or click another app's real tray icon. So this reads the
//! list Windows keeps in `HKCU\Control Panel\NotifyIconSettings` and shows each app's own icon.
//! Clicking one starts that app (an already-running app usually just brings itself forward).

use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::size_of;
use std::rc::Rc;

use tiny_skia::{FilterQuality, IntSize, Pixmap, PixmapPaint, Transform};
use windows::core::{w, GUID, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::Shell::{SHGetFileInfoW, SHGetKnownFolderPath, ShellExecuteW, KF_FLAG_DEFAULT, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::canvas::Canvas;
use crate::draw::rounded_rect;
use crate::text::TextRenderer;
use crate::ui::{Ctx, BAR_H};

const M: f32 = 14.0;
const COLS: usize = 6;
const CELL: f32 = 42.0;
const PAD: f32 = 12.0;
const MAX_APPS: usize = 18;
const FOOT: f32 = 22.0;

struct App {
    path: String,
    name: String,
    icon: Option<Pixmap>,
}

struct Panel {
    hwnd: HWND,
    scale: f32,
    canvas: Canvas,
    text: Option<Rc<RefCell<TextRenderer>>>,
    backdrop: Option<Pixmap>,
    apps: Vec<App>,
    hover: Option<usize>,
    visible: bool,
}

thread_local! {
    static PANEL: RefCell<Option<Panel>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Panel) -> R) -> Option<R> {
    PANEL.with(|p| p.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

fn init_once() -> Option<()> {
    if PANEL.with(|p| p.borrow().is_some()) {
        return Some(());
    }
    unsafe {
        let hinst = GetModuleHandleW(None).ok()?;
        let class = w!("MyWindowsTrayPanel");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_ARROW).ok()?,
            ..Default::default()
        };
        RegisterClassW(&wc);
        let scale = GetDpiForSystem() as f32 / 96.0;
        let hwnd = CreateWindowExW(WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW, class, w!("my-windows tray"), WS_POPUP, 0, 0, 100, 100, None, None, hinst, None).ok()?;
        crate::glass::exclude_from_capture(hwnd);
        let canvas = Canvas::new(hwnd, 100, 100).ok()?;
        PANEL.with(|p| {
            *p.borrow_mut() = Some(Panel { hwnd, scale, canvas, text: crate::text::shared(), backdrop: None, apps: Vec::new(), hover: None, visible: false })
        });
    }
    Some(())
}

pub fn toggle(center_px: i32) {
    if with(|p| p.visible).unwrap_or(false) {
        hide();
        return;
    }
    if init_once().is_none() {
        return;
    }
    if let Some(h) = with(|p| p.prepare(center_px)) {
        unsafe {
            let _ = ShowWindow(h, SW_SHOW);
            let _ = SetForegroundWindow(h);
        }
    }
}

fn hide() {
    if let Some(h) = with(|p| {
        p.visible = false;
        p.hwnd
    }) {
        unsafe {
            let _ = ShowWindow(h, SW_HIDE);
        }
    }
}

impl Panel {
    fn body(&self) -> (f32, f32) {
        let n = self.apps.len().max(1);
        let rows = n.div_ceil(COLS);
        let cols = n.min(COLS).max(4);
        (PAD * 2.0 + cols as f32 * CELL, PAD * 2.0 + rows as f32 * CELL + FOOT)
    }

    fn prepare(&mut self, center_px: i32) -> HWND {
        self.apps = load_apps();
        self.hover = None;
        let s = self.scale;
        let (bw, bh) = self.body();
        let (cw, ch) = (((bw + 2.0 * M) * s).round() as i32, ((bh + 2.0 * M) * s).round() as i32);
        unsafe {
            let sw = GetSystemMetrics(SM_CXSCREEN);
            let x = (center_px - cw / 2).clamp(((8.0 - M) * s) as i32, sw - cw + (M - 8.0) as i32);
            let y = ((BAR_H + 4.0 - M) * s).round() as i32;
            let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, x, y, cw, ch, SWP_NOACTIVATE);
            let _ = self.canvas.resize(cw, ch);
            self.backdrop = crate::glass::backdrop(x, y, cw, ch, 16.0, s);
        }
        self.visible = true;
        self.render();
        self.hwnd
    }

    fn hit(&self, px: i32, py: i32) -> Option<usize> {
        let (lx, ly) = (px as f32 / self.scale - M - PAD, py as f32 / self.scale - M - PAD);
        if lx < 0.0 || ly < 0.0 {
            return None;
        }
        let (c, r) = ((lx / CELL) as usize, (ly / CELL) as usize);
        let i = r * COLS + c;
        (c < COLS && i < self.apps.len()).then_some(i)
    }

    fn render(&mut self) {
        let Some(mut pm) = self.canvas.take() else { return };
        let s = self.scale;
        let (bw, bh) = self.body();
        let mut guard = self.text.as_ref().map(|t| t.borrow_mut());
        let mut c = Ctx { pm: &mut pm, text: guard.as_deref_mut(), logo: None, x: M * s, y: M * s, w: self.canvas.w as f32, h: self.canvas.h as f32, s, fade: 1.0, style: Default::default() };
        for i in 0..8 {
            let g = (8 - i) as f32 * 1.3;
            c.rrect(-g, 4.0 - g, bw + 2.0 * g, bh + 2.0 * g, 22.0 + g, [0, 0, 0, 7]);
        }
        let (bx, by) = c.pt(0.0, 0.0);
        if let Some(path) = rounded_rect(bx, by, bw * s, bh * s, 22.0 * s) {
            let tint = if self.backdrop.is_some() { [14, 14, 20, 140] } else { [24, 24, 30, 235] };
            crate::glass::fill_glass(c.pm, &path, (bx, by, bw * s, bh * s), self.backdrop.as_ref(), tint, 40, false, s);
        }
        if self.apps.is_empty() {
            c.text("No tray apps found", PAD + 4.0, PAD + 26.0, 12.5, [255, 255, 255], 0.7, bw);
        }
        for (i, a) in self.apps.iter().enumerate() {
            let (cx, cy) = (PAD + (i % COLS) as f32 * CELL, PAD + (i / COLS) as f32 * CELL);
            if self.hover == Some(i) {
                c.rrect(cx + 2.0, cy + 2.0, CELL - 4.0, CELL - 4.0, 11.0, [255, 255, 255, 38]);
            }
            if let Some(ic) = &a.icon {
                let (px, py) = c.pt(cx + (CELL - 26.0) / 2.0, cy + (CELL - 26.0) / 2.0);
                let k = 26.0 * s / ic.width() as f32;
                c.pm.draw_pixmap(0, 0, ic.as_ref(), &PixmapPaint { quality: FilterQuality::Bilinear, ..Default::default() }, Transform::from_scale(k, k).post_translate(px, py), None);
            }
        }
        if let Some(a) = self.hover.and_then(|i| self.apps.get(i)) {
            c.text(&a.name, PAD + 2.0, bh - 9.0, 11.5, [255, 255, 255], 0.75, bw - 2.0 * PAD);
        }
        drop(guard);
        self.canvas.present(pm);
    }
}

// ---------------------------------------------------------------- data

fn load_apps() -> Vec<App> {
    let mut out: Vec<App> = Vec::new();
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, w!("Control Panel\\NotifyIconSettings"), 0, KEY_READ, &mut key).is_err() {
            return out;
        }
        let mut idx = 0u32;
        loop {
            let mut name = [0u16; 128];
            let mut len = name.len() as u32;
            if RegEnumKeyExW(key, idx, PWSTR(name.as_mut_ptr()), &mut len, None, PWSTR::null(), None, None).is_err() {
                break;
            }
            idx += 1;
            let mut sub = HKEY::default();
            if RegOpenKeyExW(key, PCWSTR(name.as_ptr()), 0, KEY_READ, &mut sub).is_err() {
                continue;
            }
            let exe = read_str(sub, w!("ExecutablePath")).and_then(|p| resolve(&p));
            let tip = read_str(sub, w!("InitialTooltip"));
            let _ = RegCloseKey(sub);
            let Some(path) = exe else { continue };
            if !std::path::Path::new(&path).exists() || out.iter().any(|a| a.path.eq_ignore_ascii_case(&path)) {
                continue;
            }
            let stem = path.rsplit('\\').next().unwrap_or("").trim_end_matches(".exe").to_string();
            let name = tip.filter(|t| !t.is_empty()).unwrap_or(stem);
            out.push(App { icon: icon_of(&path), path, name });
            if out.len() >= MAX_APPS {
                break;
            }
        }
        let _ = RegCloseKey(key);
    }
    out
}

unsafe fn read_str(key: HKEY, value: PCWSTR) -> Option<String> {
    let mut buf = [0u16; 520];
    let mut size = (buf.len() * 2) as u32;
    RegQueryValueExW(key, value, None, None, Some(buf.as_mut_ptr() as *mut u8), Some(&mut size)).ok().ok()?;
    let n = (size as usize / 2).min(buf.len());
    let s = String::from_utf16_lossy(&buf[..n]);
    Some(s.trim_end_matches('\0').to_string())
}

/// Windows stores some paths as `{known-folder-guid}\rest`. Turn those into real paths.
fn resolve(p: &str) -> Option<String> {
    if !p.starts_with('{') {
        return Some(p.to_string());
    }
    let end = p.find('}')?;
    let guid = GUID::try_from(&p[1..end]).ok()?;
    unsafe {
        let base = SHGetKnownFolderPath(&guid, KF_FLAG_DEFAULT, None).ok()?;
        let s = base.to_string().ok();
        CoTaskMemFree(Some(base.0 as *const c_void));
        Some(format!("{}{}", s?, &p[end + 1..]))
    }
}

/// The app's own icon as a premultiplied RGBA pixmap.
fn icon_of(path: &str) -> Option<Pixmap> {
    unsafe {
        let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let mut sfi = SHFILEINFOW::default();
        SHGetFileInfoW(PCWSTR(wide.as_ptr()), FILE_ATTRIBUTE_NORMAL, Some(&mut sfi), size_of::<SHFILEINFOW>() as u32, SHGFI_ICON | SHGFI_LARGEICON);
        if sfi.hIcon.is_invalid() {
            return None;
        }
        let mut ii = ICONINFO::default();
        let result = (|| {
            GetIconInfo(sfi.hIcon, &mut ii).ok()?;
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
                // Old-style icon: transparency lives in the mask bitmap.
                let mut mask = vec![0u8; n * 4];
                let mut mi = bmi;
                GetDIBits(dc, ii.hbmMask, 0, h as u32, Some(mask.as_mut_ptr() as *mut c_void), &mut mi, DIB_RGB_COLORS);
                for (p, m) in buf.chunks_exact_mut(4).zip(mask.chunks_exact(4)) {
                    p[3] = if m[0] == 0 { 255 } else { 0 };
                }
            }
            ReleaseDC(None, dc);
            // BGRA straight -> RGBA premultiplied.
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
        let _ = DestroyIcon(sfi.hIcon);
        result
    }
}

// ---------------------------------------------------------------- window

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
            if let Some(Some(path)) = with(|p| p.hit(mx, my).map(|i| p.apps[i].path.clone())) {
                hide();
                let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
                ShellExecuteW(None, w!("open"), PCWSTR(wide.as_ptr()), None, None, SW_SHOWNORMAL);
            }
            LRESULT(0)
        }
        WM_KEYDOWN if wp.0 as u16 == VK_ESCAPE.0 => {
            hide();
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if (wp.0 & 0xFFFF) as u32 == WA_INACTIVE {
                hide();
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
