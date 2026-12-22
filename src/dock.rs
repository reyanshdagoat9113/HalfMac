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
use windows::Win32::Foundation::{BOOL, CloseHandle, COLORREF, SIZE, HWND, LPARAM, LRESULT, RECT, TRUE, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_NORMAL, WIN32_FIND_DATAW};
use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, IBindCtx, IPersistFile, CLSCTX_INPROC_SERVER, STGM_READ};
use windows::Win32::UI::Controls::Dialogs::{GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow, SHGetPropertyStoreFromParsingName, GPS_DEFAULT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Controls::{IImageList, WM_MOUSELEAVE};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::Shell::{
    IShellItem, IShellItemImageFactory, IShellLinkW, SHAppBarMessage, SHCreateItemFromParsingName, SHEmptyRecycleBinW,
    SIGDN_NORMALDISPLAY, SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY, SHGetFileInfoW, SHGetImageList, ShellExecuteW, ShellLink, ABM_GETSTATE, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, ABM_SETSTATE, ABE_BOTTOM,
    APPBARDATA,
    SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_SYSICONINDEX,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::canvas::Canvas;
use crate::draw::rounded_rect;
use crate::text::TextRenderer;
use crate::ui::Ctx;

// ---- look (dp) ----
const ICON: f32 = 46.0; // resting icon size
const GAP: f32 = 13.0; // breathing room between icons
const PADX: f32 = 12.0;
const PADY: f32 = 10.0; // keeps the dock the same height as before (66 dp)
const BODY_R: f32 = 24.0;
const SEP_EXTRA: f32 = 2.0 * GAP; // room for the divider before the Recycle Bin
const HEAD: f32 = 64.0; // room above the dock for magnified icons and the name label
const BOTTOM: f32 = 10.0; // gap under the dock
const SIDE: f32 = 80.0; // extra width each side for magnification
const MAG: f32 = 0.16; // extra size at the mouse (0.16 = 16% bigger)
const REACH: f32 = 120.0; // how far the magnification spreads
const DH: f32 = ICON + 2.0 * PADY;

const TIMER_REFRESH: usize = 1;
const TIMER_ANIM: usize = 2;
const TIMER_HIDE: usize = 3;
const TIMER_DISPLAY: usize = 4;
const TIMER_PVSHOW: usize = 5; // hover long enough: open the window previews
const TIMER_PVWATCH: usize = 6; // while previews are open: close them once the mouse is away
const BIN_PATH: &str = "shell:RecycleBinFolder";
const MAX_ICON_PX: u32 = 128;

static HWND_DOCK: AtomicIsize = AtomicIsize::new(0);
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

struct Item {
    /// What to launch and where the icon comes from (a .lnk or an .exe).
    path: String,
    exe_lower: String,
    name: String,
    wins: Vec<isize>,
    /// The Recycle Bin: always last, after a divider.
    bin: bool,
    /// Goes after the divider (running but not kept in the dock, and the Recycle Bin).
    after_div: bool,
}

struct Dock {
    hwnd: HWND,
    /// Which display this dock sits on (HMONITOR) and that display's area.
    mon: isize,
    rect: RECT,
    /// The dock on the primary display: owns the hooks and hides the Windows taskbar.
    core: bool,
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
    tb_hook: Option<HWINEVENTHOOK>,
    taskbar_state: usize,
    hidden: Vec<isize>,
    win_w_dp: f32,
    /// Blurred wallpaper behind the dock (it sits in its own strip, so it rarely changes).
    /// Current icon sizes (1.0 = resting), easing toward where the mouse wants them.
    cur: Vec<f32>,
    anim_on: bool,
    /// Apps kept in the dock (paths of .exe / .lnk / shell:AppsFolder\\..., saved in pinned.txt).
    pins: Vec<String>,
    menu_open: bool,
    /// Auto-hide: 0 = fully hidden below the screen edge, 1 = fully shown.
    slide: f32,
    shown: bool,
    suspended: bool,
    away: u32,
    edge: HWND,
    /// Registered with Windows as a bottom bar ("always shown"), so windows stop above the dock.
    reserved: bool,
    /// Dragging a kept app to reorder: (item index, mouse x where it started, moved enough to count).
    drag: Option<(usize, f32, bool)>,
    /// Consecutive checks with the mouse away from both the icon and the preview card.
    pv_miss: u32,
    /// Icons that have just changed places glide into their new spot: leftover x offset, px.
    offs: Vec<f32>,
    /// The glass body inside the window, in px: x, y, width (for the hide check).
    body: [f32; 3],
}

thread_local! {
    /// One dock per connected display. `core` marks the one on the primary display.
    static DOCK: RefCell<Vec<Dock>> = const { RefCell::new(Vec::new()) };
}

/// Run on the core (primary) dock.
fn with<R>(f: impl FnOnce(&mut Dock) -> R) -> Option<R> {
    DOCK.with(|d| d.try_borrow_mut().ok().and_then(|mut g| g.iter_mut().find(|x| x.core).map(f)))
}

/// Run on the dock that owns this window.
fn with_hwnd<R>(hwnd: HWND, f: impl FnOnce(&mut Dock) -> R) -> Option<R> {
    DOCK.with(|d| d.try_borrow_mut().ok().and_then(|mut g| g.iter_mut().find(|x| x.hwnd == hwnd).map(f)))
}

/// Run on the dock whose edge strip this is.
fn with_edge<R>(edge: HWND, f: impl FnOnce(&mut Dock) -> R) -> Option<R> {
    DOCK.with(|d| d.try_borrow_mut().ok().and_then(|mut g| g.iter_mut().find(|x| x.edge == edge).map(f)))
}

/// Run on every dock.
fn with_all(mut f: impl FnMut(&mut Dock)) {
    DOCK.with(|d| {
        if let Ok(mut g) = d.try_borrow_mut() {
            g.iter_mut().for_each(&mut f);
        }
    });
}

fn natural_w(n: usize, sep: bool) -> f32 {
    let n = n.max(1) as f32;
    n * ICON + (n - 1.0) * GAP + 2.0 * PADX + if sep { SEP_EXTRA } else { 0.0 }
}

pub fn init() -> Result<()> {
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            lpszClassName: w!("MyWindowsDock"),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        RegisterClassW(&wc);
        TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Ordering::Relaxed);
        // The thin invisible strip along the bottom edge (touching it brings the dock up).
        let ewc = WNDCLASSW {
            lpfnWndProc: Some(edge_proc),
            hInstance: hinst.into(),
            lpszClassName: w!("MyWindowsDockEdge"),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            ..Default::default()
        };
        RegisterClassW(&ewc);

        sync_monitors();
        with(|d| d.hide_taskbar());
        apply_mode();
    }
    Ok(())
}

/// One dock (and its edge strip) on one display.
unsafe fn create_dock(m: &crate::ui::Mon, core: bool) -> Result<()> {
    let hinst = GetModuleHandleW(None)?;
    let scale = m.scale;
    let win_w_dp = natural_w(7, true) + 2.0 * SIDE;
    let (ww, wh) = ((win_w_dp * scale).round() as i32, ((HEAD + DH + BOTTOM) * scale).round() as i32);
    let hwnd = CreateWindowExW(
        WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
        w!("MyWindowsDock"),
        w!("HalfMac dock"),
        WS_POPUP,
        m.rect.left,
        m.rect.top,
        ww,
        wh,
        None,
        None,
        hinst,
        None,
    )?;
    if core {
        HWND_DOCK.store(hwnd.0 as isize, Ordering::Relaxed);
    }
    let edge = CreateWindowExW(
        WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
        w!("MyWindowsDockEdge"),
        w!("HalfMac dock edge"),
        WS_POPUP,
        0,
        0,
        10,
        2,
        None,
        None,
        hinst,
        None,
    )?;
    let _ = SetLayeredWindowAttributes(edge, COLORREF(0), 1, LWA_ALPHA); // visible to the mouse, invisible to the eye
    crate::glass::exclude_from_capture(edge);
    crate::glass::exclude_from_capture(hwnd);
    let canvas = Canvas::new(hwnd, ww, wh)?;

    // Window opened / closed / shown / hidden (debounced), and focus changes. One set of hooks
    // is enough: the core dock refreshes all the docks.
    let hooks = if core {
        vec![
            SetWinEventHook(0x8001, 0x8003, None, Some(on_event), 0, 0, WINEVENT_OUTOFCONTEXT),
            SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(on_event), 0, 0, WINEVENT_OUTOFCONTEXT),
        ]
    } else {
        Vec::new()
    };

    DOCK.with(|d| {
        d.borrow_mut().push(Dock {
            hwnd,
            mon: m.h,
            rect: m.rect,
            core,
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
            tb_hook: None,
            taskbar_state: 0,
            hidden: Vec::new(),
            win_w_dp,
            cur: Vec::new(),
            anim_on: false,
            pins: load_pins(),
            menu_open: false,
            slide: 0.0,
            shown: false,
            suspended: false,
            away: 0,
            edge,
            reserved: false,
            drag: None,
            pv_miss: 0,
            offs: Vec::new(),
            body: [0.0; 3],
        });
    });
    with_hwnd(hwnd, |d| d.refresh());
    let _ = ShowWindow(edge, SW_SHOWNOACTIVATE);
    Ok(())
}

unsafe fn destroy_dock(hwnd: HWND) {
    let gone = DOCK.with(|d| {
        let mut g = d.borrow_mut();
        g.iter().position(|x| x.hwnd == hwnd).map(|i| g.remove(i))
    });
    if let Some(mut d) = gone {
        d.reserve(false);
        let _ = DestroyWindow(d.edge);
        let _ = DestroyWindow(d.hwnd);
    }
}

/// Make the docks match the connected displays (see the same idea in topbar.rs).
fn sync_monitors() {
    let mons = crate::ui::monitors();
    if mons.is_empty() {
        return;
    }
    let snap: Vec<(HWND, bool, isize)> = DOCK.with(|d| d.borrow().iter().map(|x| (x.hwnd, x.core, x.mon)).collect());
    let refit = |hwnd: HWND, m: &crate::ui::Mon| {
        with_hwnd(hwnd, |d| {
            d.mon = m.h;
            d.rect = m.rect;
            d.scale = m.scale;
            d.relayout();
        });
    };
    unsafe {
        match snap.iter().find(|s| s.1) {
            Some(core) => refit(core.0, &mons[0]),
            None => {
                let _ = create_dock(&mons[0], true);
            }
        }
        for m in mons.iter().skip(1) {
            match snap.iter().find(|s| !s.1 && s.2 == m.h) {
                Some(s) => refit(s.0, m),
                None => {
                    let _ = create_dock(m, false);
                }
            }
        }
        for s in snap.iter().filter(|s| !s.1 && !mons.iter().skip(1).any(|m| m.h == s.2)) {
            destroy_dock(s.0);
        }
    }
    apply_mode(); // new or re-fitted docks: redo the "always shown" space
}

/// Give the taskbar back (call when the app quits).
pub fn shutdown() {
    with_all(|d| unsafe {
        d.reserve(false);
        let _ = DestroyWindow(d.edge);
        if let Some(h) = d.tb_hook.take() {
            let _ = UnhookWinEvent(h);
        }
        for h in d.hooks.drain(..) {
            let _ = UnhookWinEvent(h);
        }
        if d.core {
            d.show_taskbar();
        }
    });
}

/// `--restore`: put the Windows taskbar back to how it was, without starting anything else.
pub fn restore_taskbar() {
    let saved = state_file().and_then(|f| std::fs::read_to_string(f).ok()).and_then(|t| t.trim().parse::<usize>().ok()).unwrap_or(0);
    unsafe {
        let wins = taskbar_windows();
        if let Some(&main) = wins.first() {
            let mut abd = APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, hWnd: HWND(main as *mut c_void), ..Default::default() };
            abd.lParam = LPARAM((saved & 0xFF) as isize);
            SHAppBarMessage(ABM_SETSTATE, &mut abd);
        }
        for h in wins {
            let _ = ShowWindow(HWND(h as *mut c_void), SW_SHOWNA);
        }
    }
    if let Some(f) = state_file() {
        let _ = std::fs::remove_file(f);
    }
}

/// Fullscreen app in front on the display with this area (game, video): keep that display's
/// dock and its edge strip out of the way.
pub fn set_suspended_on(area: RECT, on: bool) {
    with_all(|d| unsafe {
        let r = d.rect;
        if (r.left, r.top, r.right, r.bottom) != (area.left, area.top, area.right, area.bottom) {
            return;
        }
        d.suspended = on;
        if on {
            crate::preview::hide();
        }
        d.reserve(!on && crate::settings::DOCK_FIXED.load(std::sync::atomic::Ordering::Relaxed));
        if on {
            d.shown = false;
            d.slide = 0.0;
            let _ = KillTimer(d.hwnd, TIMER_HIDE);
            let _ = ShowWindow(d.hwnd, SW_HIDE);
            let _ = ShowWindow(d.edge, SW_HIDE);
        } else {
            let _ = ShowWindow(d.edge, SW_SHOWNOACTIVATE);
            if crate::settings::DOCK_FIXED.load(std::sync::atomic::Ordering::Relaxed) {
                d.set_shown(true);
            }
        }
    });
}

/// Apply the "Dock: auto-hide / always shown" setting to every dock right now.
pub fn apply_mode() {
    let fixed = crate::settings::DOCK_FIXED.load(std::sync::atomic::Ordering::Relaxed);
    with_all(|d| {
        d.reserve(fixed && !d.suspended);
        if fixed {
            d.set_shown(true);
        } else {
            d.away = 0; // the usual timer now slides it away once the mouse is off it
            d.kick();
        }
    });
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

fn state_file() -> Option<std::path::PathBuf> {
    Some(app_dir()?.join("taskbar-state.txt"))
}

fn is_taskbar(h: HWND) -> bool {
    let mut class = [0u16; 40];
    let n = unsafe { GetClassNameW(h, &mut class) } as usize;
    matches!(String::from_utf16_lossy(&class[..n]).as_str(), "Shell_TrayWnd" | "Shell_SecondaryTrayWnd")
}

/// Fires for show / move events from Explorer's taskbar thread: whenever the taskbar tries to
/// slide in or show itself (mouse at the bottom edge), put it straight back.
unsafe extern "system" fn on_taskbar_event(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if hwnd.0.is_null() || id_object != 0 {
        return;
    }
    if is_taskbar(hwnd) && IsWindowVisible(hwnd).as_bool() {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
}

impl Dock {
    /// Auto-hide the taskbar (frees its screen space) and hide its window.
    fn hide_taskbar(&mut self) {
        unsafe {
            let wins = taskbar_windows();
            if let Some(&main) = wins.first() {
                let mut abd = APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, hWnd: HWND(main as *mut c_void), ..Default::default() };
                if self.taskbar_state == 0 {
                    // Remember how the taskbar was before we touched it. If an earlier run didn't
                    // get to put it back (crash, killed), that saved value is the real original.
                    let saved = state_file().and_then(|f| std::fs::read_to_string(f).ok()).and_then(|t| t.trim().parse::<usize>().ok());
                    let orig = saved.unwrap_or_else(|| {
                        let now = SHAppBarMessage(ABM_GETSTATE, &mut abd) & 0xFF;
                        if let Some(f) = state_file() {
                            let _ = std::fs::write(f, now.to_string());
                        }
                        now
                    });
                    self.taskbar_state = orig | 0x8000_0000;
                }
                abd.lParam = LPARAM(((self.taskbar_state & 0xFF) | 1) as isize); // ABS_AUTOHIDE
                SHAppBarMessage(ABM_SETSTATE, &mut abd);
            }
            for &h in &wins {
                let _ = ShowWindow(HWND(h as *mut c_void), SW_HIDE);
            }
            // Watch its thread so it can never slide or pop back in.
            if let Some(h) = self.tb_hook.take() {
                let _ = UnhookWinEvent(h);
            }
            if let Some(&main) = wins.first() {
                let mut pid = 0u32;
                let tid = GetWindowThreadProcessId(HWND(main as *mut c_void), Some(&mut pid));
                if pid != 0 && tid != 0 {
                    let h = SetWinEventHook(0x8002, 0x800B, None, Some(on_taskbar_event), pid, tid, WINEVENT_OUTOFCONTEXT);
                    if !h.is_invalid() {
                        self.tb_hook = Some(h);
                    }
                }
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
            if let Some(f) = state_file() {
                let _ = std::fs::remove_file(f);
            }
        }
    }

    // ------------------------------------------------------------ items

    fn refresh(&mut self) {
        // Pins may have been changed from another display's dock.
        self.pins = load_pins();
        let wins = running_windows();

        let mut items: Vec<Item> = Vec::new();
        let pins = self.pins.clone();
        for p in pins {
            let Some((key, name)) = self.pin_info(&p) else { continue };
            let ws: Vec<isize> = wins.iter().filter(|(k, _, _)| *k == key && !key.is_empty()).map(|(_, _, h)| *h).collect();
            items.push(Item { path: p, exe_lower: key, name, wins: ws, bin: false, after_div: false });
        }
        // Running apps that aren't kept in the dock go after the divider, in a stable order.
        let mut extra: Vec<Item> = Vec::new();
        for (key, path, hwnd) in &wins {
            if items.iter().any(|i| i.exe_lower == *key) {
                continue;
            }
            if let Some(it) = extra.iter_mut().find(|i| i.exe_lower == *key) {
                it.wins.push(*hwnd);
            } else {
                let name = if path.starts_with("shell:") {
                    shell_display_name(path).unwrap_or_else(|| "App".into())
                } else {
                    let stem = path.rsplit('\\').next().unwrap_or("").trim_end_matches(".exe").trim_end_matches(".EXE");
                    titleize(stem)
                };
                extra.push(Item { path: path.clone(), exe_lower: key.clone(), name, wins: vec![*hwnd], bin: false, after_div: true });
            }
        }
        for it in &extra {
            if !self.seen.contains(&it.exe_lower) {
                self.seen.push(it.exe_lower.clone());
            }
        }
        extra.sort_by_key(|it| self.seen.iter().position(|s| *s == it.exe_lower).unwrap_or(usize::MAX));
        items.extend(extra);

        // Recycle Bin at the very end (icon changes when it has something in it).
        let full = bin_full();
        self.icons.insert(BIN_PATH.to_string(), bin_icon(full));
        if self.icons.get(BIN_PATH).map(|o| o.is_some()).unwrap_or(false) {
            items.push(Item { path: BIN_PATH.to_string(), exe_lower: String::new(), name: "Recycle Bin".into(), wins: Vec::new(), bin: true, after_div: true });
        }

        for it in &items {
            if !self.icons.contains_key(&it.path) {
                self.icons.insert(it.path.clone(), load_icon(&it.path));
            }
        }
        self.items = items;
        self.cur.resize(self.items.len(), 1.0);
        self.relayout();
    }

    /// For a kept app: the key used to match its running windows, and its display name.
    fn pin_info(&mut self, p: &str) -> Option<(String, String)> {
        if let Some(aumid) = p.strip_prefix("shell:AppsFolder\\") {
            let name = shell_display_name(p).unwrap_or_else(|| aumid.to_string());
            return Some((format!("aumid:{}", aumid.to_lowercase()), name));
        }
        if !std::path::Path::new(p).exists() {
            return None;
        }
        let stem = p.rsplit('\\').next().unwrap_or("");
        if p.to_lowercase().ends_with(".lnk") {
            let key = match self.lnk_cache.get(p) {
                Some(k) => k.clone(),
                None => {
                    let k = match link_target(p) {
                        Some(t) => t.to_lowercase(),
                        None => aumid_of_path(p).map(|a| format!("aumid:{}", a.to_lowercase())).unwrap_or_default(),
                    };
                    self.lnk_cache.insert(p.to_string(), k.clone());
                    k
                }
            };
            Some((key, stem.trim_end_matches(".lnk").trim_end_matches(".LNK").to_string()))
        } else {
            Some((p.to_lowercase(), titleize(stem.trim_end_matches(".exe").trim_end_matches(".EXE"))))
        }
    }

    fn save_pins(&self) {
        if let Some(f) = app_dir().map(|d| d.join("pinned.txt")) {
            let _ = std::fs::write(f, self.pins.join("\n"));
        }
    }

    /// Resize and re-center the window for the current number of icons, then redraw.
    fn relayout(&mut self) {
        let s = self.scale;
        self.win_w_dp = natural_w(self.items.len(), self.sep_idx().is_some()) + 2.0 * SIDE;
        unsafe {
            let (sw, sh) = (self.rect.right - self.rect.left, self.rect.bottom - self.rect.top);
            let (ww, wh) = (((self.win_w_dp * s).round() as i32).min(sw), ((HEAD + DH + BOTTOM) * s).round() as i32);
            let _ = self.canvas.resize(ww, wh);

            let (wx, wy) = (self.rect.left + (sw - ww) / 2, self.rect.top + sh - wh);
            let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, wx, wy, ww, wh, SWP_NOACTIVATE | SWP_NOZORDER);
            // Edge strip: the full width of this display, 2 px tall, at the very bottom.
            let _ = SetWindowPos(self.edge, HWND_TOPMOST, self.rect.left, self.rect.bottom - 2, sw, 2, SWP_NOACTIVATE);
        }
        self.render();
    }

    // ------------------------------------------------------------ drawing

    /// Index of the first icon after the divider (None if there's nothing on one of the sides).
    fn sep_idx(&self) -> Option<usize> {
        self.items.iter().position(|i| i.after_div).filter(|&i| i > 0)
    }

    /// Where each icon wants to be sized, from the mouse position (1.0 = resting).
    fn targets(&self) -> Vec<f32> {
        let s = self.scale;
        let n = self.items.len();
        let ww = self.canvas.w as f32 / s;
        let Some(m) = self.mouse.map(|x| x / s) else { return vec![1.0; n] };
        let sep = self.sep_idx();
        let mut x = (ww - natural_w(n, sep.is_some())) / 2.0 + PADX;
        (0..n)
            .map(|i| {
                if Some(i) == sep {
                    x += SEP_EXTRA;
                }
                let cx = x + ICON / 2.0;
                x += ICON + GAP;
                let d = ((m - cx).abs() / REACH).min(1.0);
                1.0 + MAG * 0.5 * (1.0 + (std::f32::consts::PI * d).cos())
            })
            .collect()
    }

    /// Keep (or give back) a strip along the bottom of this display so maximized windows stop
    /// above the dock instead of sitting under it.
    fn reserve(&mut self, on: bool) {
        unsafe {
            let mut abd = APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, hWnd: self.hwnd, uEdge: ABE_BOTTOM, ..Default::default() };
            if !on {
                if self.reserved {
                    SHAppBarMessage(ABM_REMOVE, &mut abd);
                    self.reserved = false;
                }
                return;
            }
            if !self.reserved {
                abd.uCallbackMessage = WM_APP + 40; // not used, but the call wants one
                SHAppBarMessage(ABM_NEW, &mut abd);
                self.reserved = true;
            }
            let h = ((DH + BOTTOM) * self.scale).round() as i32;
            let r = self.rect;
            abd.rc = RECT { left: r.left, top: r.bottom - h, right: r.right, bottom: r.bottom };
            SHAppBarMessage(ABM_QUERYPOS, &mut abd);
            abd.rc.top = abd.rc.bottom - h;
            SHAppBarMessage(ABM_SETPOS, &mut abd);
        }
    }

    /// Slide the dock up (mouse at the bottom edge) or away (mouse left it).
    fn set_shown(&mut self, v: bool) {
        if v == self.shown || (v && self.suspended) {
            return;
        }
        // "Always shown": the dock never slides away on its own.
        if !v && !self.suspended && crate::settings::DOCK_FIXED.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        self.shown = v;
        unsafe {
            if v {
                self.away = 0;
                let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
                let _ = SetWindowPos(self.edge, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                SetTimer(self.hwnd, TIMER_HIDE, 250, None);
            } else {
                let _ = KillTimer(self.hwnd, TIMER_HIDE);
            }
        }
        self.kick();
    }

    /// Called every 250 ms while shown: slide away once the mouse has been off the dock for a bit.
    fn check_away(&mut self) {
        if self.menu_open {
            self.away = 0;
            return;
        }
        unsafe {
            let mut pt = windows::Win32::Foundation::POINT::default();
            let mut r = RECT::default();
            if GetCursorPos(&mut pt).is_err() || GetWindowRect(self.hwnd, &mut r).is_err() {
                return;
            }
            let s = self.scale;
            let (bottom, left, right) = (self.rect.bottom, self.rect.left, self.rect.right);
            let (x0, x1) = (r.left as f32 + self.body[0] - 30.0 * s, r.left as f32 + self.body[0] + self.body[2] + 30.0 * s);
            let y0 = r.top as f32 + self.body[1] - 14.0 * s;
            let (px, py) = (pt.x as f32, pt.y as f32);
            let inside = (px >= x0 && px <= x1 && py >= y0) || (pt.y >= bottom - 3 && pt.x >= left && pt.x < right) // parked on the edge counts too
                || crate::preview::contains_cursor();
            if inside {
                self.away = 0;
            } else {
                self.away += 1;
                if self.away >= 2 {
                    self.set_shown(false);
                }
            }
        }
    }

    /// Ease the icon sizes (and the slide) toward their targets. True while still moving.
    fn step(&mut self) -> bool {
        let mut moving = false;
        let goal = if self.shown { 1.0 } else { 0.0 };
        let d = goal - self.slide;
        if d.abs() < 0.003 {
            self.slide = goal;
        } else {
            self.slide += d * if self.shown { 0.55 } else { 0.3 };
            moving = true;
        }
        self.offs.resize(self.items.len(), 0.0);
        for o in self.offs.iter_mut() {
            if o.abs() < 0.4 {
                *o = 0.0;
            } else {
                *o *= 0.80; // a gentle glide (smaller = snappier)
                moving = true;
            }
        }
        let t = self.targets();
        self.cur.resize(t.len(), 1.0);
        for (c, t) in self.cur.iter_mut().zip(t) {
            let d = t - *c;
            if d.abs() < 0.004 {
                *c = t;
            } else {
                *c += d * 0.34;
                moving = true;
            }
        }
        moving
    }

    /// Start the short animation timer (only runs while icons are changing size).
    fn kick(&mut self) {
        if !self.anim_on {
            unsafe { SetTimer(self.hwnd, TIMER_ANIM, 16, None) };
            self.anim_on = true;
        }
    }

    fn render(&mut self) {
        let Some(mut pm) = self.canvas.take() else { return };
        let s = self.scale;
        let (wpx, hpx) = (self.canvas.w as f32, self.canvas.h as f32);
        let ww = wpx / s;
        let n = self.items.len();
        let sep = self.sep_idx();
        self.cur.resize(n, 1.0);
        let scales = self.cur.clone();
        let total = if n == 0 {
            natural_w(1, false)
        } else {
            scales.iter().map(|k| ICON * k).sum::<f32>() + (n as f32 - 1.0) * GAP + 2.0 * PADX + if sep.is_some() { SEP_EXTRA } else { 0.0 }
        };
        let left = (ww - total) / 2.0;

        let mut guard = self.text.as_ref().map(|t| t.borrow_mut());
        let mut c = Ctx { pm: &mut pm, text: guard.as_deref_mut(), logo: None, x: 0.0, y: 0.0, w: wpx, h: hpx, s, fade: 1.0, style: Default::default() };

        // Soft shadow under the dock, cut out where the glass is so the glass stays clear.
        for i in 0..9 {
            let g = (9 - i) as f32 * 1.5;
            c.rrect(left - g, HEAD + 5.0 - g, total + 2.0 * g, DH + 2.0 * g, BODY_R + g, [0, 0, 0, 5]);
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
            if Some(i) == sep {
                // Thin divider between kept apps and everything else.
                let lx = x + (SEP_EXTRA - GAP) / 2.0;
                c.rrect(lx, bottom - ICON * 0.86, 1.0, ICON * 0.8, 0.5, [255, 255, 255, 70]);
                x += SEP_EXTRA;
            }
            let size = ICON * scales[i];
            let top = bottom - size;
            let xd = x + self.offs.get(i).copied().unwrap_or(0.0) / s; // gliding after a reorder
            let icon = self.icons.get(&it.path).and_then(|o| o.as_ref());
            draw_icon(&mut c, xd, top, size, icon);
            if !it.wins.is_empty() {
                // One dot per open window (up to three).
                let dot = 4.0;
                let n = it.wins.len().min(3) as f32;
                let total = n * dot + (n - 1.0) * 3.0;
                let x0 = xd + ICON * scales[i] / 2.0 - total / 2.0;
                for k in 0..n as usize {
                    c.rrect(x0 + k as f32 * (dot + 3.0), HEAD + DH - 5.0, dot, dot, dot / 2.0, [255, 255, 255, 200]);
                }
            }
            rects.push([xd * s, top * s, (xd + size) * s, bottom * s]);
            x += size + GAP;
        }

        // Name bubble above the hovered icon: small frosted glass with a tail, like the Mac.
        if let Some(i) = self.hover {
            if let (Some(it), Some(r)) = (self.items.get(i), rects.get(i)) {
                c.set_style(true, false);
                let label = if it.wins.len() > 1 { format!("{} ({})", it.name, it.wins.len()) } else { it.name.clone() };
                let tw = c.text_width(&label, 12.5);
                let (lw, lh) = (tw + 24.0, 26.0);
                let cx = (r[0] + r[2]) / 2.0 / s;
                let lx = (cx - lw / 2.0).clamp(4.0, ww - lw - 4.0);
                let ly = (r[1] / s - lh - 12.0).max(2.0);
                let (px, py, pw, ph) = (lx * s, ly * s, lw * s, lh * s);
                if let Some(path) = rounded_rect(px, py, pw, ph, 10.0 * s) {
                    crate::glass::fill_glass(c.pm, &path, (px, py, pw, ph), None, [92, 94, 104, 150], 60, true, s);
                }
                // Tail pointing at the icon.
                let (tx, ty) = (cx.clamp(lx + 12.0, lx + lw - 12.0) * s, (ly + lh) * s);
                let mut pb = tiny_skia::PathBuilder::new();
                pb.move_to(tx - 6.0 * s, ty - 0.5 * s);
                pb.line_to(tx, ty + 6.0 * s);
                pb.line_to(tx + 6.0 * s, ty - 0.5 * s);
                pb.close();
                if let Some(tail) = pb.finish() {
                    c.fill(&tail, [92, 94, 104, 150]);
                }
                c.text(&label, lx + 12.0, ly + 17.5, 12.5, [255, 255, 255], 1.0, tw + 8.0);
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
        self.body = [bx, by, bw];
        let off = ((1.0 - self.slide) * (DH + BOTTOM + 16.0) * s).round() as i32;
        self.canvas.present_shifted(pm, off);
    }

    fn hit(&self, px: f32, py: f32) -> Option<usize> {
        if self.slide < 0.9 {
            return None;
        }
        let s = self.scale;
        let body_top = HEAD * s;
        self.rects.iter().position(|r| {
            let half_gap = GAP * s / 2.0;
            px >= r[0] - half_gap && px <= r[2] + half_gap && py >= r[1].min(body_top) && py <= r[3] + PADY * s
        })
    }

    /// Open the window previews for the icon under the mouse (if it has open windows).
    fn show_preview(&mut self) {
        let Some(i) = self.hover else { return };
        let Some(it) = self.items.get(i) else { return };
        if it.wins.is_empty() || self.slide < 0.9 || self.drag.is_some() || self.menu_open {
            return;
        }
        let Some(r) = self.rects.get(i).copied() else { return };
        unsafe {
            let mut wr = RECT::default();
            if GetWindowRect(self.hwnd, &mut wr).is_err() {
                return;
            }
            let anchor = wr.left + ((r[0] + r[2]) / 2.0) as i32;
            let bottom = wr.top + (self.body[1] - 8.0 * self.scale) as i32;
            crate::preview::show(&crate::preview::windows_with_titles(&it.wins), anchor, bottom, self.rect, self.scale);
            self.pv_miss = 0;
            SetTimer(self.hwnd, TIMER_PVWATCH, 150, None);
        }
    }

    /// Is this icon a kept app (the only kind that can be dragged around)?
    fn is_pinned(&self, i: usize) -> bool {
        self.items.get(i).map(|it| !it.after_div && !it.bin).unwrap_or(false)
    }

    /// Move the dragged kept app to where the mouse is (swapping with the icon under it).
    fn drag_to(&mut self, mx: f32, _my: f32) {
        let Some((from, start, active)) = self.drag else { return };
        if !active && (mx - start).abs() < 6.0 {
            return;
        }
        // Judge by where each slot really is (not where a gliding icon happens to be right now),
        // otherwise an icon sliding past the mouse would get swapped back and forth.
        let half_gap = GAP * self.scale / 2.0;
        let mut to = (0..self.rects.len())
            .find(|&k| {
                let off = self.offs.get(k).copied().unwrap_or(0.0);
                mx >= self.rects[k][0] - off - half_gap && mx <= self.rects[k][2] - off + half_gap
            })
            .unwrap_or(from);
        if !self.is_pinned(to) {
            to = from;
        }
        if to != from {
            // Each icon keeps its drawn spot at first, then glides into its new slot.
            let n = self.rects.len();
            self.offs.resize(n, 0.0);
            let xs: Vec<f32> = self.rects.iter().map(|r| r[0]).collect(); // drawn now (with glides)
            let base: Vec<f32> = (0..n).map(|k| xs[k] - self.offs[k]).collect(); // the slots
            if from < n && to < n {
                let mut shown = xs.clone();
                let v = shown.remove(from);
                shown.insert(to, v);
                for k in 0..n {
                    self.offs[k] = shown[k] - base[k];
                }
            }
            let it = self.items.remove(from);
            let path = it.path.clone();
            self.items.insert(to, it);
            if from < self.cur.len() && to < self.cur.len() {
                let c = self.cur.remove(from);
                self.cur.insert(to, c);
            }
            if let Some(pi) = self.pins.iter().position(|p| *p == path) {
                let p = self.pins.remove(pi);
                // Put it right before/after the pin of the icon it took the place of.
                let target = self.items.get(if to > from { to - 1 } else { to + 1 }).map(|o| o.path.clone());
                let at = target.and_then(|t| self.pins.iter().position(|q| *q == t)).map(|k| if to > from { k + 1 } else { k });
                self.pins.insert(at.unwrap_or(pi).min(self.pins.len()), p);
            }
            self.save_pins();
            self.drag = Some((to, start, true));
        } else {
            self.drag = Some((from, start, true));
        }
    }

    fn activate(&self, i: usize) {
        let Some(it) = self.items.get(i) else { return };
        unsafe {
            if let Some(&top) = it.wins.first() {
                // Several windows: if one of them is already in front, bring up the one that
                // has been waiting longest, so repeated clicks go through all of them.
                let fg = GetForegroundWindow().0 as isize;
                let pick = if it.wins.len() > 1 && it.wins.contains(&fg) { *it.wins.last().unwrap() } else { top };
                let h = HWND(pick as *mut c_void);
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

/// The liquid glass body, after the macOS dock: light frosted glass (the blurred wallpaper
/// shows through), a bright thin rim that is strongest at the top, a soft sheen across the
/// top half, and a little bounce light inside the bottom edge.
fn glass_body(pm: &mut Pixmap, path: &tiny_skia::Path, x: f32, y: f32, w: f32, h: f32, s: f32) {
    let id = Transform::identity();
    // Blurred wallpaper + a light milky tint. Without the capture, fake the frost with a stronger tint.
    // Fully see-through: no blur, no tint. Only the light on the edges shows.
    // Sheen: brighter at the top, fading toward the bottom.
    fill_vgrad(pm, path, y, y + h, [255, 255, 255, 7], [255, 255, 255, 0]);
    // Bounce light inside the bottom edge.
    if let Some(sh) = LinearGradient::new(
        Point::from_xy(x, y + h),
        Point::from_xy(x, y + h * 0.6),
        vec![GradientStop::new(0.0, Color::from_rgba8(235, 242, 255, 8)), GradientStop::new(1.0, Color::from_rgba8(235, 242, 255, 0))],
        SpreadMode::Pad,
        id,
    ) {
        let mut p = Paint::default();
        p.anti_alias = true;
        p.shader = sh;
        pm.fill_path(path, &p, FillRule::Winding, id, None);
    }
    // Faint inner edge glow, just inside the outline.
    let inset = 1.6 * s;
    if let Some(inner) = rounded_rect(x + inset, y + inset, w - 2.0 * inset, h - 2.0 * inset, (BODY_R * s - inset).max(2.0)) {
        let mut p = Paint::default();
        p.set_color_rgba8(255, 255, 255, 16);
        p.anti_alias = true;
        let stroke = tiny_skia::Stroke { width: 0.8 * s, ..Default::default() };
        pm.stroke_path(&inner, &p, &stroke, id, None);
    }
    // Outline: bright at the top, softer along the sides, with a glint at the bottom-right.
    if let Some(sh) = LinearGradient::new(
        Point::from_xy(x, y),
        Point::from_xy(x + w * 0.35, y + h),
        vec![
            GradientStop::new(0.0, Color::from_rgba8(255, 255, 255, 235)),
            GradientStop::new(0.5, Color::from_rgba8(255, 255, 255, 105)),
            GradientStop::new(1.0, Color::from_rgba8(255, 255, 255, 190)),
        ],
        SpreadMode::Pad,
        id,
    ) {
        let mut p = Paint::default();
        p.anti_alias = true;
        p.shader = sh;
        let stroke = tiny_skia::Stroke { width: (0.75 * s).max(1.0), ..Default::default() };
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

/// Just the app's own icon: no tile, shadow or outline around it.
fn draw_icon(c: &mut Ctx, x: f32, y: f32, size: f32, icon: Option<&Pixmap>) {
    let s = c.s;
    if let Some(ic) = icon {
        let (px, py, pw) = (x * s, y * s, size * s);
        let k = pw / ic.width() as f32;
        c.pm.draw_pixmap(
            0,
            0,
            ic.as_ref(),
            &PixmapPaint { quality: FilterQuality::Bilinear, ..Default::default() },
            Transform::from_scale(k, k).post_translate(px, py),
            None,
        );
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
            // Store apps all run inside this host: ask the window which app it really is.
            if lower.ends_with("applicationframehost.exe") {
                if let Some(aumid) = window_aumid(h) {
                    col.out.push((format!("aumid:{}", aumid.to_lowercase()), format!("shell:AppsFolder\\{aumid}"), h.0 as isize));
                }
                return TRUE;
            }
            col.out.push((lower, exe, h.0 as isize));
        }
    }
    TRUE
}

pub fn running_windows() -> Vec<(String, String, isize)> {
    let mut col = Collect { out: Vec::new(), me: unsafe { GetCurrentProcessId() } };
    unsafe {
        let _ = EnumWindows(Some(collect_windows), LPARAM(&mut col as *mut _ as isize));
    }
    col.out
}

/// Bring the next (or previous) open window to the front, in a fixed order that does not change
/// when you switch (unlike Alt+Tab, which goes by most recently used). Goes round and round.
pub fn cycle_windows(forward: bool) {
    let mut all: Vec<isize> = running_windows().into_iter().map(|w| w.2).collect();
    all.sort_unstable();
    all.dedup();
    if all.is_empty() {
        return;
    }
    unsafe {
        let fg = GetForegroundWindow().0 as isize;
        let n = all.len();
        let next = match all.iter().position(|&h| h == fg) {
            Some(i) if forward => (i + 1) % n,
            Some(i) => (i + n - 1) % n,
            None => 0,
        };
        let h = HWND(all[next] as *mut c_void);
        if IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
        let _ = SetForegroundWindow(h);
    }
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
    // Ask the shell for the app's real icon (works for .exe, .lnk and Store apps alike).
    if let Some(pm) = shell_icon(path) {
        return Some(pm);
    }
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
        shrink(r?)
    }
}

fn shrink(pm: Pixmap) -> Option<Pixmap> {
    if pm.width() > MAX_ICON_PX {
        let mut small = Pixmap::new(MAX_ICON_PX, MAX_ICON_PX)?;
        let k = MAX_ICON_PX as f32 / pm.width() as f32;
        small.draw_pixmap(0, 0, pm.as_ref(), &PixmapPaint { quality: FilterQuality::Bilinear, ..Default::default() }, Transform::from_scale(k, k), None);
        return Some(small);
    }
    Some(pm)
}

unsafe fn hicon_to_pixmap(hicon: HICON) -> Option<Pixmap> {
    let mut ii = ICONINFO::default();
    GetIconInfo(hicon, &mut ii).ok()?;
    let result = if ii.hbmColor.is_invalid() { None } else { bitmap_to_pixmap(ii.hbmColor, Some(ii.hbmMask)) };
    let _ = DeleteObject(ii.hbmColor);
    let _ = DeleteObject(ii.hbmMask);
    result
}

/// A 32-bit bitmap (with alpha, or with a separate mask) as a premultiplied RGBA pixmap.
unsafe fn bitmap_to_pixmap(color: HBITMAP, mask_bm: Option<HBITMAP>) -> Option<Pixmap> {
    let mut bm = BITMAP::default();
    GetObjectW(color, size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut c_void));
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
    GetDIBits(dc, color, 0, h as u32, Some(buf.as_mut_ptr() as *mut c_void), &mut bmi, DIB_RGB_COLORS);
    if buf.chunks_exact(4).all(|p| p[3] == 0) {
        match mask_bm {
            Some(mbm) => {
                // Old-style icon: transparency lives in the mask.
                let mut mask = vec![0u8; n * 4];
                let mut mi = bmi;
                GetDIBits(dc, mbm, 0, h as u32, Some(mask.as_mut_ptr() as *mut c_void), &mut mi, DIB_RGB_COLORS);
                for (p, m) in buf.chunks_exact_mut(4).zip(mask.chunks_exact(4)) {
                    p[3] = if m[0] == 0 { 255 } else { 0 };
                }
            }
            None => buf.chunks_exact_mut(4).for_each(|p| p[3] = 255),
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
}

fn parse_item(path: &str) -> Option<IShellItem> {
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe { SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None::<&IBindCtx>).ok() }
}

/// The app's own icon from the shell, at up to 256 px (also Store apps via shell:AppsFolder).
fn shell_icon(path: &str) -> Option<Pixmap> {
    let item = parse_item(path)?;
    unsafe {
        let factory: IShellItemImageFactory = item.cast().ok()?;
        let hbm = factory.GetImage(SIZE { cx: 256, cy: 256 }, SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK).ok()?;
        let pm = bitmap_to_pixmap(hbm, None);
        let _ = DeleteObject(hbm);
        shrink(pm?)
    }
}

fn shell_display_name(path: &str) -> Option<String> {
    let item = parse_item(path)?;
    unsafe {
        let n = item.GetDisplayName(SIGDN_NORMALDISPLAY).ok()?;
        let s = n.to_string().ok();
        CoTaskMemFree(Some(n.0 as *const c_void));
        s.filter(|x| !x.is_empty())
    }
}

/// The app identity of a window (what Store apps use instead of an exe path).
fn window_aumid(h: HWND) -> Option<String> {
    unsafe {
        let store: IPropertyStore = SHGetPropertyStoreForWindow(h).ok()?;
        let pv = store.GetValue(&PKEY_AppUserModel_ID).ok()?;
        let p = PropVariantToStringAlloc(&pv).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const c_void));
        s.filter(|x| !x.is_empty())
    }
}

/// The same identity read from a shortcut file (for kept Store apps).
fn aumid_of_path(path: &str) -> Option<String> {
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let store: IPropertyStore = SHGetPropertyStoreFromParsingName(PCWSTR(wide.as_ptr()), None::<&IBindCtx>, GPS_DEFAULT).ok()?;
        let pv = store.GetValue(&PKEY_AppUserModel_ID).ok()?;
        let p = PropVariantToStringAlloc(&pv).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const c_void));
        s.filter(|x| !x.is_empty())
    }
}

// ---------------------------------------------------------------- kept apps (pinned.txt)

/// Where HalfMac keeps its small files. (Earlier builds used a folder called "my-windows": move it over.)
pub(crate) fn app_dir() -> Option<std::path::PathBuf> {
    let base = std::path::PathBuf::from(std::env::var("LOCALAPPDATA").ok()?);
    let (dir, old) = (base.join("HalfMac"), base.join("my-windows"));
    if !dir.exists() && old.exists() {
        let _ = std::fs::rename(&old, &dir);
    }
    let _ = std::fs::create_dir_all(&dir);
    Some(dir)
}

/// The kept apps. First run: start from what was pinned to the Windows taskbar.
fn load_pins() -> Vec<String> {
    let file = app_dir().map(|d| d.join("pinned.txt"));
    if let Some(Ok(text)) = file.as_ref().map(std::fs::read_to_string) {
        return text.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
    }
    let mut pins: Vec<String> = Vec::new();
    if let Ok(appdata) = std::env::var("APPDATA") {
        let dir = format!("{appdata}\\Microsoft\\Internet Explorer\\Quick Launch\\User Pinned\\TaskBar");
        if let Ok(rd) = std::fs::read_dir(dir) {
            pins = rd
                .filter_map(|e| e.ok())
                .map(|e| e.path().to_string_lossy().to_string())
                .filter(|p| p.to_lowercase().ends_with(".lnk"))
                .collect();
            pins.sort_by_key(|p| p.to_lowercase());
        }
    }
    if let Some(f) = file {
        let _ = std::fs::write(f, pins.join("\n"));
    }
    pins
}

/// "Add App...": pick an .exe or shortcut.
unsafe fn pick_app() -> Option<String> {
    let mut file = [0u16; 520];
    let filter: Vec<u16> = "Apps and shortcuts\0*.exe;*.lnk\0\0".encode_utf16().collect();
    let mut ofn = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(file.as_mut_ptr()),
        nMaxFile: file.len() as u32,
        Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    if !GetOpenFileNameW(&mut ofn).as_bool() {
        return None;
    }
    let n = file.iter().position(|&c| c == 0).unwrap_or(file.len());
    Some(String::from_utf16_lossy(&file[..n]))
}

// ---------------------------------------------------------------- right-click menu

const CMD_OPEN: usize = 1;
const CMD_KEEP: usize = 2;
const CMD_REMOVE: usize = 3;
const CMD_CLOSE: usize = 4;
const CMD_ADD: usize = 5;
const CMD_EMPTY: usize = 6;
const CMD_AUTOSTART: usize = 7;
const CMD_QUIT: usize = 8;
/// Window picks in the menu are CMD_WIN + index.
const CMD_WIN: usize = 100;
const CMD_WIN_MAX: usize = 20;

fn window_title(h: isize) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetWindowTextW(HWND(h as *mut c_void), &mut buf) } as usize;
    let t = String::from_utf16_lossy(&buf[..n.min(255)]);
    if t.chars().count() > 48 {
        format!("{}...", t.chars().take(46).collect::<String>())
    } else if t.is_empty() {
        "(untitled)".into()
    } else {
        t
    }
}

/// The right-click menu (liquid glass, see menu.rs); returns the chosen command (0 = none).
unsafe fn show_menu(hwnd: HWND, entries: &[(usize, String, bool)]) -> usize {
    let scale = with_hwnd(hwnd, |d| d.scale).unwrap_or(1.0);
    crate::menu::show(entries, scale)
}

impl Dock {
    /// What to offer for a right-click at (px, py): the icon it hit and the menu entries.
    fn menu_plan(&self, px: f32, py: f32) -> (Option<usize>, Vec<(usize, String, bool)>) {
        let hit = self.hit(px, py);
        let Some(i) = hit else {
            return (
                None,
                vec![
                    (CMD_ADD, "Add App to Dock...".into(), false),
                    (CMD_AUTOSTART, "Start at Login".into(), crate::startup::is_enabled()),
                    (CMD_QUIT, "Quit HalfMac".into(), false),
                ],
            );
        };
        let it = &self.items[i];
        let mut e: Vec<(usize, String, bool)> = Vec::new();
        // Several windows: list each one by its title, so a window can be picked directly.
        if it.wins.len() > 1 {
            let fg = unsafe { GetForegroundWindow().0 as isize };
            for (k, &h) in it.wins.iter().take(CMD_WIN_MAX).enumerate() {
                e.push((CMD_WIN + k, window_title(h), h == fg));
            }
            e.push((0, String::new(), false)); // separator
        }
        e.push((CMD_OPEN, "Open".to_string(), false));
        if it.bin {
            e.push((CMD_EMPTY, "Empty Recycle Bin".into(), false));
        } else {
            if !it.wins.is_empty() {
                e.push((CMD_CLOSE, "Close".into(), false));
            }
            if self.pins.contains(&it.path) {
                e.push((CMD_REMOVE, "Remove from Dock".into(), false));
            } else {
                e.push((CMD_KEEP, "Keep in Dock".into(), false));
            }
        }
        (Some(i), e)
    }

    fn run_cmd(&mut self, idx: Option<usize>, cmd: usize) {
        let Some(it) = idx.and_then(|i| self.items.get(i)) else { return };
        let path = it.path.clone();
        match cmd {
            CMD_OPEN => self.activate(idx.unwrap()),
            c if c >= CMD_WIN && c < CMD_WIN + CMD_WIN_MAX => unsafe {
                if let Some(&h) = it.wins.get(c - CMD_WIN) {
                    let h = HWND(h as *mut c_void);
                    if IsIconic(h).as_bool() {
                        let _ = ShowWindow(h, SW_RESTORE);
                    }
                    let _ = SetForegroundWindow(h);
                }
            },
            CMD_KEEP => {
                if !self.pins.contains(&path) {
                    self.pins.push(path);
                    self.save_pins();
                    self.refresh();
                }
            }
            CMD_REMOVE => {
                self.pins.retain(|p| *p != path);
                self.save_pins();
                self.refresh();
            }
            CMD_CLOSE => unsafe {
                for &h in &it.wins {
                    let _ = PostMessageW(HWND(h as *mut c_void), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            },
            CMD_EMPTY => unsafe {
                let _ = SHEmptyRecycleBinW(None, PCWSTR::null(), 0);
                self.refresh();
            },
            _ => {}
        }
    }
}

// ---------------------------------------------------------------- recycle bin

fn bin_full() -> bool {
    use windows::Win32::UI::Shell::{SHQueryRecycleBinW, SHQUERYRBINFO};
    unsafe {
        let mut info = SHQUERYRBINFO { cbSize: size_of::<SHQUERYRBINFO>() as u32, ..Default::default() };
        SHQueryRecycleBinW(PCWSTR::null(), &mut info).is_ok() && info.i64NumItems > 0
    }
}

fn bin_icon(full: bool) -> Option<Pixmap> {
    use windows::Win32::UI::Shell::{SHGetStockIconInfo, SHGSI_SYSICONINDEX, SHSTOCKICONINFO, SIID_RECYCLER, SIID_RECYCLERFULL};
    unsafe {
        let mut info = SHSTOCKICONINFO { cbSize: size_of::<SHSTOCKICONINFO>() as u32, ..Default::default() };
        SHGetStockIconInfo(if full { SIID_RECYCLERFULL } else { SIID_RECYCLER }, SHGSI_SYSICONINDEX, &mut info).ok()?;
        let list = SHGetImageList::<IImageList>(4).ok()?;
        let hicon = list.GetIcon(info.iSysImageIndex, 1).ok()?;
        let pm = hicon_to_pixmap(hicon);
        let _ = DestroyIcon(hicon);
        shrink(pm?)
    }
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
            with_hwnd(hwnd, |d| {
                if !d.tracking {
                    let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                    let _ = TrackMouseEvent(&mut tme);
                    d.tracking = true;
                }
                d.mouse = Some(mx as f32);
                if d.drag.is_some() {
                    d.drag_to(mx as f32, my as f32);
                    crate::preview::hide();
                }
                let before = d.hover;
                d.hover = d.hit(mx as f32, my as f32);
                if d.hover != before && d.drag.is_none() {
                    let has = d.hover.and_then(|i| d.items.get(i)).map(|it| !it.wins.is_empty()).unwrap_or(false);
                    if has {
                        if crate::preview::is_visible() {
                            d.show_preview(); // already open: follow the mouse to the next app
                        } else {
                            SetTimer(hwnd, TIMER_PVSHOW, 130, None);
                        }
                    } else {
                        let _ = KillTimer(hwnd, TIMER_PVSHOW);
                    }
                }
                d.kick();
            });
            LRESULT(0)
        }
        m if m == WM_MOUSELEAVE => {
            with_hwnd(hwnd, |d| {
                d.tracking = false;
                d.mouse = None;
                d.hover = None;
                let _ = KillTimer(hwnd, TIMER_PVSHOW);
                d.kick();
            });
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let (mx, my) = xy(lp);
            with_hwnd(hwnd, |d| {
                if let Some(i) = d.hit(mx as f32, my as f32) {
                    if d.is_pinned(i) {
                        d.drag = Some((i, mx as f32, false));
                        let _ = SetCapture(hwnd);
                    }
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (mx, my) = xy(lp);
            let _ = ReleaseCapture();
            with_hwnd(hwnd, |d| {
                let dragged = d.drag.take().map(|(_, _, active)| active).unwrap_or(false);
                if dragged {
                    // Dropped: tell the other displays' docks about the new order.
                    unsafe { SetTimer(HWND(HWND_DOCK.load(Ordering::Relaxed) as *mut c_void), TIMER_REFRESH, 60, None) };
                } else if let Some(i) = d.hit(mx as f32, my as f32) {
                    crate::preview::hide();
                    d.activate(i);
                }
            });
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            with_hwnd(hwnd, |d| d.drag = None);
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let (mx, my) = xy(lp);
            crate::preview::hide();
            if let Some((idx, entries)) = with_hwnd(hwnd, |d| {
                d.menu_open = true;
                d.menu_plan(mx as f32, my as f32)
            }) {
                // The menu runs its own message loop, so nothing may stay borrowed here.
                let cmd = show_menu(hwnd, &entries);
                if cmd == CMD_ADD {
                    let picked = pick_app();
                    with_hwnd(hwnd, |d| {
                        d.menu_open = false;
                        if let Some(p) = picked {
                            if !d.pins.contains(&p) {
                                d.pins.push(p);
                                d.save_pins();
                                d.refresh();
                            }
                        }
                    });
                } else if cmd == CMD_AUTOSTART {
                    crate::startup::set(!crate::startup::is_enabled());
                    with_hwnd(hwnd, |d| d.menu_open = false);
                } else if cmd == CMD_QUIT {
                    with_hwnd(hwnd, |d| d.menu_open = false);
                    PostQuitMessage(0);
                } else {
                    with_hwnd(hwnd, |d| {
                        d.menu_open = false;
                        d.away = 0;
                        d.run_cmd(idx, cmd);
                    });
                }
            } else {
                with_hwnd(hwnd, |d| d.menu_open = false);
            }
            // Pins / windows may have changed: bring every display's dock up to date.
            SetTimer(HWND(HWND_DOCK.load(Ordering::Relaxed) as *mut c_void), TIMER_REFRESH, 60, None);
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_TIMER => {
            if wp.0 == TIMER_ANIM {
                with_hwnd(hwnd, |d| {
                    let moving = d.step();
                    d.render();
                    d.hover = d.mouse.and_then(|_| d.hover);
                    if !moving {
                        let _ = KillTimer(hwnd, TIMER_ANIM);
                        d.anim_on = false;
                        if !d.shown && d.slide == 0.0 {
                            let _ = ShowWindow(d.hwnd, SW_HIDE);
                        }
                    }
                });
            } else if wp.0 == TIMER_DISPLAY {
                let _ = KillTimer(hwnd, TIMER_DISPLAY);
                sync_monitors();
            } else if wp.0 == TIMER_PVSHOW {
                let _ = KillTimer(hwnd, TIMER_PVSHOW);
                with_hwnd(hwnd, |d| d.show_preview());
            } else if wp.0 == TIMER_PVWATCH {
                with_hwnd(hwnd, |d| {
                    if !crate::preview::is_visible() {
                        let _ = KillTimer(hwnd, TIMER_PVWATCH);
                        return;
                    }
                    let on_icon = d.hover.and_then(|i| d.items.get(i)).map(|it| !it.wins.is_empty()).unwrap_or(false);
                    if on_icon || crate::preview::contains_cursor() {
                        d.pv_miss = 0;
                    } else {
                        d.pv_miss += 1;
                        if d.pv_miss >= 3 || d.slide < 0.9 {
                            crate::preview::hide();
                            let _ = KillTimer(hwnd, TIMER_PVWATCH);
                        }
                    }
                });
            } else if wp.0 == TIMER_HIDE {
                with_hwnd(hwnd, |d| d.check_away());
            } else if wp.0 == TIMER_REFRESH {
                let _ = KillTimer(hwnd, TIMER_REFRESH);
                with_all(|d| d.refresh());
            }
            LRESULT(0)
        }
        WM_DISPLAYCHANGE | WM_DPICHANGED => {
            // Every dock gets this; the core one re-fits all of them (and adds/removes docks).
            if with_hwnd(hwnd, |d| d.core) == Some(true) {
                sync_monitors();
                SetTimer(hwnd, TIMER_DISPLAY, 800, None); // the new scale can arrive a moment late
            }
            LRESULT(0)
        }
        m if m != 0 && m == TASKBAR_CREATED.load(Ordering::Relaxed) => {
            // Explorer restarted and made a fresh taskbar.
            with(|d| d.hide_taskbar());
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// The invisible strip at the bottom edge: the mouse touching it brings the dock up
/// (not while a button is held, so dragging a window down there doesn't trigger it).
unsafe extern "system" fn edge_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEMOVE => {
            if wp.0 & 0x0001 == 0 {
                with_edge(hwnd, |d| d.set_shown(true));
            }
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
