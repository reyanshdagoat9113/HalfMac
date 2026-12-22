//! Top bar: a slim bar across the main screen, like the macOS menu bar.
//!
//! Left: a logo button (opens Start) and the name of the app in front.
//! Right: Wi-Fi, battery, and the date/time. Click them to open the matching Windows panel.
//! The bar has no background at all: only the items are drawn.
//! The island floats in the exact middle of this bar (see `island::TOP_MARGIN`).
//!
//! - It is a Windows "app bar", so maximized windows stop below it instead of under it.
//! - Hidden automatically while a fullscreen app (game, video) is in front.
//! - Light: no polling loop. One timer ticks on the minute (clock, battery, Wi-Fi),
//!   a window-focus event updates the app name, and it only redraws when something changed.

use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::null_mut;
use std::rc::Rc;

use tiny_skia::{BlendMode, Paint, Rect, Transform};
use windows::core::{w, Result, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::NetworkManagement::WiFi::*;
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    keybd_event, TrackMouseEvent, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, TME_LEAVE, TRACKMOUSEEVENT, VK_CONTROL, VK_D, VK_LEFT,
    VK_LWIN, VK_N, VK_RIGHT, VK_TAB,
};
use windows::Win32::UI::Shell::{
    SHAppBarMessage, ShellExecuteW, ABE_TOP, ABM_ACTIVATE, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS,
    ABM_WINDOWPOSCHANGED, APPBARDATA,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::canvas::Canvas;
use crate::controls::{self, Bt, WM_CONTROLS};
use crate::icons;
use crate::text::TextRenderer;
use crate::ui::{arc_path, Ctx, BAR_H};

const WM_APPBAR: u32 = WM_APP + 3;
const ABN_POSCHANGED: usize = 1;
const ABN_FULLSCREENAPP: usize = 2;
const TIMER_CLOCK: usize = 1;
const TIMER_DISPLAY: usize = 2;
const CLOCK_24H: bool = true;
/// The app name gets this much room (dp); the window buttons start right after it, always at the same spot.
const NAME_W: f32 = 170.0;
const BTN_X: f32 = 42.0 + NAME_W + 12.0;

/// The bar itself is fully transparent. Text and icons get a soft dark shadow so they stay
/// readable on bright wallpapers (alpha 0-255, offset in dp).
const SHADOW_ALPHA: u8 = 120;
const SHADOW_DY: f32 = 0.9;

#[derive(Clone, Copy, PartialEq)]
enum BarHit {
    Logo,
    TaskView,
    SwitchWin,
    SwitchDesk,
    NewDesk,
    Wifi,
    Battery,
    Clock,
    Volume,
    Bluetooth,
    Brightness,
}

#[derive(Clone, Copy, PartialEq)]
enum Wifi {
    /// No Wi-Fi adapter (desktop PC): hide the icon.
    None,
    Disconnected,
    /// Signal quality 0-100.
    Connected(u32),
}

#[derive(Clone, Copy, PartialEq)]
struct Battery {
    percent: u8,
    charging: bool,
}

struct Bar {
    hwnd: HWND,
    /// Which display this bar sits on (HMONITOR) and that display's area / scale.
    mon: isize,
    rect: RECT,
    /// The bar on the primary display: owns the foreground hook and the quick-settings panel.
    core: bool,
    scale: f32,
    canvas: Canvas,
    text: Option<Rc<RefCell<TextRenderer>>>,
    hook: Option<HWINEVENTHOOK>,
    app: String,
    clock: String,
    battery: Option<Battery>,
    wifi: Wifi,
    hover: Option<BarHit>,
    tracking: bool,
    vol: Option<(f32, bool)>,
    has_brightness: bool,
    /// Clickable areas from the last draw, in canvas pixels.
    hits: Vec<([f32; 4], BarHit)>,
}

thread_local! {
    /// One bar per connected display. The first one is the "core" bar (primary display).
    static BAR: RefCell<Vec<Bar>> = const { RefCell::new(Vec::new()) };
}

/// Run on the core (primary) bar.
fn with<R>(f: impl FnOnce(&mut Bar) -> R) -> Option<R> {
    BAR.with(|b| b.try_borrow_mut().ok().and_then(|mut g| g.iter_mut().find(|x| x.core).map(f)))
}

/// Run on the bar that owns this window.
fn with_hwnd<R>(hwnd: HWND, f: impl FnOnce(&mut Bar) -> R) -> Option<R> {
    BAR.with(|b| b.try_borrow_mut().ok().and_then(|mut g| g.iter_mut().find(|x| x.hwnd == hwnd).map(f)))
}

/// Run on every bar.
fn with_all(mut f: impl FnMut(&mut Bar)) {
    BAR.with(|b| {
        if let Ok(mut g) = b.try_borrow_mut() {
            g.iter_mut().for_each(&mut f);
        }
    });
}

fn core_hwnd() -> Option<HWND> {
    with(|b| b.hwnd)
}

pub fn init() -> Result<()> {
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        let class = w!("MyWindowsTopBar");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        RegisterClassW(&wc);

        sync_monitors();
        let core = core_hwnd().ok_or_else(windows::core::Error::from_win32)?;
        let _ = crate::popover::init(core);
        controls::bt_refresh(core.0 as isize);
    }
    Ok(())
}

/// One transparent bar on one display.
unsafe fn create_bar(m: &crate::ui::Mon, core: bool) -> Result<()> {
    let hinst = GetModuleHandleW(None)?;
    let scale = m.scale;
    let (sw, bh) = (m.rect.right - m.rect.left, (BAR_H * scale).round() as i32);
    let hwnd = CreateWindowExW(
        WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
        w!("MyWindowsTopBar"),
        w!("HalfMac top bar"),
        WS_POPUP,
        m.rect.left,
        m.rect.top,
        sw,
        bh,
        None,
        None,
        hinst,
        None,
    )?;

    crate::glass::exclude_from_capture(hwnd);
    let canvas = Canvas::new(hwnd, sw, bh)?;
    let hook = core.then(|| SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(on_foreground), 0, 0, WINEVENT_OUTOFCONTEXT));

    BAR.with(|b| {
        b.borrow_mut().push(Bar {
            hwnd,
            mon: m.h,
            rect: m.rect,
            core,
            scale,
            canvas,
            text: crate::text::shared(),
            hook,
            app: app_name(GetForegroundWindow()),
            clock: String::new(),
            battery: None,
            wifi: Wifi::None,
            hover: None,
            tracking: false,
            vol: None,
            has_brightness: controls::brightness().is_some(),
            hits: Vec::new(),
        });
    });

    // Reserve the strip at the top of this display.
    let mut abd = appbar_data(hwnd);
    abd.uCallbackMessage = WM_APPBAR;
    SHAppBarMessage(ABM_NEW, &mut abd);
    with_hwnd(hwnd, |b| b.reserve());
    with_hwnd(hwnd, |b| b.refresh_all());
    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    arm_clock(hwnd);
    Ok(())
}

unsafe fn destroy_bar(hwnd: HWND) {
    let gone = BAR.with(|b| {
        let mut g = b.borrow_mut();
        g.iter().position(|x| x.hwnd == hwnd).map(|i| g.remove(i))
    });
    if gone.is_some() {
        let mut abd = appbar_data(hwnd);
        SHAppBarMessage(ABM_REMOVE, &mut abd);
        let _ = DestroyWindow(hwnd);
    }
}

/// Make the set of bars match the connected displays: re-fit the ones that stay, add new
/// ones, drop the ones whose display is gone. The core bar always sits on the primary display.
fn sync_monitors() {
    let mons = crate::ui::monitors();
    if mons.is_empty() {
        return;
    }
    let snap: Vec<(HWND, bool, isize)> = BAR.with(|b| b.borrow().iter().map(|x| (x.hwnd, x.core, x.mon)).collect());
    let refit = |hwnd: HWND, m: &crate::ui::Mon| {
        with_hwnd(hwnd, |b| {
            b.mon = m.h;
            b.rect = m.rect;
            b.scale = m.scale;
            b.reserve();
        });
    };
    unsafe {
        match snap.iter().find(|s| s.1) {
            Some(core) => refit(core.0, &mons[0]),
            None => {
                let _ = create_bar(&mons[0], true);
            }
        }
        for m in mons.iter().skip(1) {
            match snap.iter().find(|s| !s.1 && s.2 == m.h) {
                Some(s) => refit(s.0, m),
                None => {
                    let _ = create_bar(m, false);
                }
            }
        }
        for s in snap.iter().filter(|s| !s.1 && !mons.iter().skip(1).any(|m| m.h == s.2)) {
            destroy_bar(s.0);
        }
    }
    crate::island::raise();
}

/// Give the reserved screen space back (call when the app quits).
pub fn shutdown() {
    with_all(|b| unsafe {
        let mut abd = appbar_data(b.hwnd);
        SHAppBarMessage(ABM_REMOVE, &mut abd);
        if let Some(h) = b.hook.take() {
            let _ = UnhookWinEvent(h);
        }
    });
}

fn appbar_data(hwnd: HWND) -> APPBARDATA {
    APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, hWnd: hwnd, uEdge: ABE_TOP, ..Default::default() }
}

/// Wake on the next minute boundary, so the clock is right without polling.
fn arm_clock(hwnd: HWND) {
    unsafe {
        let t = GetLocalTime();
        let ms = (59 - t.wSecond as u32) * 1000 + (1000 - t.wMilliseconds as u32) + 40;
        SetTimer(hwnd, TIMER_CLOCK, ms.max(1000), None);
    }
}

impl Bar {
    /// Ask Windows for the top strip, then move the bar into the area it granted.
    fn reserve(&mut self) {
        unsafe {
            let (sw, bh) = (self.rect.right - self.rect.left, (BAR_H * self.scale).round() as i32);
            let _ = self.canvas.resize(sw, bh);
            let mut abd = appbar_data(self.hwnd);
            abd.rc = RECT { left: self.rect.left, top: self.rect.top, right: self.rect.right, bottom: self.rect.top + bh };
            SHAppBarMessage(ABM_QUERYPOS, &mut abd);
            abd.rc.bottom = abd.rc.top + bh;
            SHAppBarMessage(ABM_SETPOS, &mut abd);
            let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, abd.rc.left, abd.rc.top, sw, bh, SWP_NOACTIVATE);
        }
        self.render();
        crate::island::raise(); // the island must stay above the bar
    }

    fn refresh_all(&mut self) {
        self.vol = controls::volume();
        self.clock = format_clock();
        self.battery = read_battery();
        self.wifi = read_wifi();
        self.render();
    }

    fn hit_test(&self, px: i32, py: i32) -> Option<BarHit> {
        let (x, y) = (px as f32, py as f32);
        self.hits.iter().find(|(r, _)| x >= r[0] && x <= r[2] && y >= r[1] && y <= r[3]).map(|(_, h)| *h)
    }

    fn render(&mut self) {
        let Some(mut pm) = self.canvas.take() else { return };
        let s = self.scale;
        let (wpx, hpx) = (self.canvas.w as f32, self.canvas.h as f32);

        let mut guard = self.text.as_ref().map(|t| t.borrow_mut());
        let mut c = Ctx {
            pm: &mut pm,
            text: guard.as_deref_mut(),
            logo: None,
            x: 0.0,
            y: 0.0,
            w: wpx,
            h: hpx,
            s,
            fade: 1.0,
            style: Default::default(),
        };
        let total_w = wpx / s; // dp
        let mid = BAR_H / 2.0;
        let base = mid + 4.6; // text baseline for ~13 dp text

        // ---- layout (dp) ----
        let app = self.app.clone();
        let clock = self.clock.clone();
        c.set_style(false, false);
        let clock_w = c.text_width(&clock, 13.0);
        let clock_x = total_w - 14.0 - clock_w;
        let mut x = clock_x - 22.0;

        let battery = self.battery.map(|b| {
            let label = format!("{}%", b.percent);
            let tw = c.text_width(&label, 12.0);
            let group = 25.0 + 5.0 + tw;
            let left = x - group;
            x = left - 22.0;
            (b, label, tw, left, group)
        });
        let wifi = (self.wifi != Wifi::None).then(|| {
            let cx = x - 9.0;
            x = cx - 9.0 - 22.0;
            cx
        });

        // Quick-setting icons sit left of Wi-Fi: volume, Bluetooth, brightness.
        let mut edge = x + 22.0;
        let mut quick: Vec<(BarHit, f32)> = Vec::new();
        let bt_state = controls::bt();
        for h in [BarHit::Volume, BarHit::Bluetooth, BarHit::Brightness] {
            let show = match h {
                BarHit::Volume => self.vol.is_some(),
                BarHit::Bluetooth => bt_state != Bt::Missing,
                _ => self.has_brightness,
            };
            if show {
                let cx = edge - 14.0 - 13.0;
                edge = cx - 13.0;
                quick.push((h, cx));
            }
        }

        // Window buttons: fixed spots right after the logo (they never move with the app name).
        let mut wbtn: Vec<(BarHit, f32)> = Vec::new();
        let mut bx = BTN_X;
        for h in [BarHit::TaskView, BarHit::SwitchWin, BarHit::SwitchDesk, BarHit::NewDesk] {
            wbtn.push((h, bx + 13.0));
            bx += 28.0;
        }

        // ---- clickable areas ----
        let mut hits: Vec<([f32; 4], BarHit)> = Vec::new();
        let mut area = |c: &Ctx, lx0: f32, lx1: f32, h: BarHit| {
            let (x0, y0) = c.pt(lx0, 4.0);
            let (x1, y1) = c.pt(lx1, BAR_H - 4.0);
            hits.push(([x0, y0, x1, y1], h));
        };
        area(&c, 8.0, 34.0, BarHit::Logo);
        for (h, cx) in &wbtn {
            area(&c, cx - 13.0, cx + 13.0, *h);
        }
        area(&c, clock_x - 8.0, total_w - 6.0, BarHit::Clock);
        if let Some((_, _, _, left, group)) = &battery {
            area(&c, left - 8.0, left + group + 8.0, BarHit::Battery);
        }
        if let Some(cx) = wifi {
            area(&c, cx - 17.0, cx + 17.0, BarHit::Wifi);
        }
        for (h, cx) in &quick {
            area(&c, cx - 13.0, cx + 13.0, *h);
        }

        // Hover highlight.
        if let Some(h) = self.hover {
            if let Some((r, _)) = hits.iter().find(|(_, k)| *k == h) {
                let to_dp = |v: f32| v / s;
                c.rrect(to_dp(r[0]), 4.0, to_dp(r[2] - r[0]), BAR_H - 8.0, 6.0, [255, 255, 255, 34]);
            }
        }

        // ---- draw everything twice: a dark shadow first, then the real thing ----
        for pass in [Pass::Shadow, Pass::Normal] {
            let dy = if pass == Pass::Shadow { SHADOW_DY } else { 0.0 };
            let ink = |rgb: [u8; 3], a: f32| -> ([u8; 3], f32) {
                if pass == Pass::Shadow { ([0, 0, 0], a * SHADOW_ALPHA as f32 / 255.0) } else { (rgb, a) }
            };
            let col = |rgba: [u8; 4]| -> [u8; 4] {
                if pass == Pass::Shadow {
                    [0, 0, 0, (rgba[3] as f32 * SHADOW_ALPHA as f32 / 255.0) as u8]
                } else {
                    rgba
                }
            };

            // Logo: four squares.
            let (lx, ly, sq, gap) = (15.0, mid - 5.6 + dy, 5.0, 1.2);
            for (ox, oy) in [(0.0, 0.0), (sq + gap, 0.0), (0.0, sq + gap), (sq + gap, sq + gap)] {
                c.rrect(lx + ox, ly + oy, sq, sq, 1.0, col([255, 255, 255, 235]));
            }

            // App name (semibold).
            c.set_style(true, false);
            let (rgb, a) = ink([255, 255, 255], 1.0);
            c.text(&app, 42.0, base + dy, 13.0, rgb, a, NAME_W);
            c.set_style(false, false);

            // Window buttons.
            for (h, cx) in &wbtn {
                match h {
                    BarHit::TaskView => icons::task_view(&mut c, *cx, mid + dy, &col),
                    BarHit::SwitchWin => icons::switch_window(&mut c, *cx, mid + dy, &col),
                    BarHit::SwitchDesk => icons::switch_desktop(&mut c, *cx, mid + dy, &col),
                    _ => icons::new_desktop(&mut c, *cx, mid + dy, &col),
                }
            }

            // Clock.
            let (rgb, a) = ink([245, 245, 247], 1.0);
            c.text(&clock, clock_x, base + dy, 13.0, rgb, a, clock_w + 8.0);

            // Battery.
            if let Some((b, label, tw, left, _)) = &battery {
                draw_battery(&mut c, *left, mid + dy, *b, &col);
                let (rgb, a) = ink([245, 245, 247], 1.0);
                c.text(label, left + 30.0, base - 0.4 + dy, 12.0, rgb, a, tw + 8.0);
            }

            // Wi-Fi.
            if let Some(cx) = wifi {
                draw_wifi(&mut c, cx, mid + 5.5 + dy, self.wifi, &col);
            }

            // Volume / Bluetooth / brightness.
            for (h, cx) in &quick {
                match h {
                    BarHit::Volume => {
                        let (v, m) = self.vol.unwrap_or((0.0, false));
                        icons::speaker(&mut c, *cx, mid + dy, v, m, &col);
                    }
                    BarHit::Bluetooth => icons::bluetooth(&mut c, *cx, mid + dy, bt_state == Bt::On, &col),
                    _ => icons::sun(&mut c, *cx, mid + dy, &col),
                }
            }
        }

        // Make every clickable area catch the mouse. A layered window ignores clicks on fully
        // transparent pixels, so lay an invisible (alpha 1) tint under the items.
        let mut p = Paint::default();
        p.set_color_rgba8(0, 0, 0, 1);
        p.blend_mode = BlendMode::DestinationOver;
        for (r, _) in &hits {
            if let Some(rect) = Rect::from_ltrb(r[0], r[1], r[2], r[3]) {
                c.pm.fill_rect(rect, &p, Transform::identity(), None);
            }
        }

        drop(guard);
        self.hits = hits;
        self.canvas.present(pm);
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Pass {
    Shadow,
    Normal,
}

/// `col` turns a normal color into this pass's color (white-ish, or the dark shadow).
fn draw_battery(c: &mut Ctx, lx: f32, mid: f32, b: Battery, col: &dyn Fn([u8; 4]) -> [u8; 4]) {
    let (w, h) = (22.0, 11.0);
    let top = mid - h / 2.0;
    // Outline + nub.
    let (x, y) = c.pt(lx + 0.5, top + 0.5);
    let s = c.s;
    if let Some(p) = crate::draw::rounded_rect(x, y, (w - 1.0) * s, (h - 1.0) * s, 3.2 * s) {
        c.stroke(&p, 1.1, col([255, 255, 255, 160]), false);
    }
    c.rrect(lx + w + 0.8, mid - 2.2, 1.8, 4.4, 0.9, col([255, 255, 255, 130]));
    // Fill.
    let color = if b.charging {
        [52, 199, 89, 255]
    } else if b.percent <= 15 {
        [255, 69, 58, 255]
    } else {
        [255, 255, 255, 235]
    };
    let inner = (w - 4.0) * (b.percent as f32 / 100.0).clamp(0.04, 1.0);
    c.rrect(lx + 2.0, top + 2.0, inner, h - 4.0, 1.6, col(color));
}

/// Three arcs and a dot, lit according to signal strength.
fn draw_wifi(c: &mut Ctx, cx_dp: f32, base_dp: f32, state: Wifi, col: &dyn Fn([u8; 4]) -> [u8; 4]) {
    let lit = match state {
        Wifi::Connected(q) => 1 + (q.min(99) / 34) as usize, // 1..=3
        _ => 0,
    };
    let (cx, cy) = c.pt(cx_dp, base_dp);
    let s = c.s;
    let half = std::f32::consts::FRAC_PI_4 * 1.05;
    let up = -std::f32::consts::FRAC_PI_2;
    for (i, r) in [4.2f32, 7.4, 10.6].iter().enumerate() {
        let a = if i < lit { 240 } else { 80 };
        if let Some(p) = arc_path(cx, cy, r * s, up - half, half * 2.0) {
            c.stroke(&p, 1.5, col([255, 255, 255, a]), false);
        }
    }
    let a = if lit > 0 { 240 } else { 80 };
    c.rrect(cx_dp - 1.4, base_dp - 1.4, 2.8, 2.8, 1.4, col([255, 255, 255, a]));
}

// ---------------------------------------------------------------- data sources

fn format_clock() -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let t = unsafe { GetLocalTime() };
    let day = DAYS[(t.wDayOfWeek as usize).min(6)];
    let month = MONTHS[(t.wMonth as usize).clamp(1, 12) - 1];
    if CLOCK_24H {
        format!("{day} {month} {}  {:02}:{:02}", t.wDay, t.wHour, t.wMinute)
    } else {
        let (h12, ampm) = (if t.wHour % 12 == 0 { 12 } else { t.wHour % 12 }, if t.wHour < 12 { "AM" } else { "PM" });
        format!("{day} {month} {}  {h12}:{:02} {ampm}", t.wDay, t.wMinute)
    }
}

fn read_battery() -> Option<Battery> {
    let mut st = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut st).ok()? };
    // 128 = no battery, 255 = unknown.
    if st.BatteryFlag & 128 != 0 || st.BatteryLifePercent > 100 {
        return None;
    }
    Some(Battery { percent: st.BatteryLifePercent, charging: st.BatteryFlag & 8 != 0 || st.ACLineStatus == 1 })
}

fn read_wifi() -> Wifi {
    unsafe {
        let mut version = 0u32;
        let mut handle = windows::Win32::Foundation::HANDLE::default();
        if WlanOpenHandle(2, None, &mut version, &mut handle) != 0 {
            return Wifi::None;
        }
        let mut result = Wifi::None;
        let mut list: *mut WLAN_INTERFACE_INFO_LIST = null_mut();
        if WlanEnumInterfaces(handle, None, &mut list) == 0 && !list.is_null() {
            if (*list).dwNumberOfItems > 0 {
                let info = &(*list).InterfaceInfo[0];
                result = Wifi::Disconnected;
                if info.isState == wlan_interface_state_connected {
                    let mut size = 0u32;
                    let mut data: *mut c_void = null_mut();
                    let rc = WlanQueryInterface(
                        handle,
                        &info.InterfaceGuid,
                        wlan_intf_opcode_current_connection,
                        None,
                        &mut size,
                        &mut data,
                        None,
                    );
                    if rc == 0 && !data.is_null() {
                        let attrs = &*(data as *const WLAN_CONNECTION_ATTRIBUTES);
                        result = Wifi::Connected(attrs.wlanAssociationAttributes.wlanSignalQuality);
                        WlanFreeMemory(data);
                    }
                }
            }
            WlanFreeMemory(list as *const c_void);
        }
        WlanCloseHandle(handle, None);
        result
    }
}

/// A friendly name for whatever is in front.
fn app_name(hwnd: HWND) -> String {
    unsafe {
        if hwnd.0.is_null() {
            return "Desktop".into();
        }
        let mut class = [0u16; 64];
        let n = GetClassNameW(hwnd, &mut class) as usize;
        let class = String::from_utf16_lossy(&class[..n]);
        if matches!(class.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd") {
            return "Desktop".into();
        }

        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let mut stem = String::new();
        if let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            let mut buf = [0u16; 520];
            let mut len = buf.len() as u32;
            if QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok() {
                let path = String::from_utf16_lossy(&buf[..len as usize]);
                stem = path.rsplit('\\').next().unwrap_or("").trim_end_matches(".exe").trim_end_matches(".EXE").to_string();
            }
            let _ = CloseHandle(h);
        }

        // Store apps and settings all run inside ApplicationFrameHost: use the window title.
        if stem.eq_ignore_ascii_case("ApplicationFrameHost") || stem.is_empty() {
            let mut t = [0u16; 128];
            let n = GetWindowTextW(hwnd, &mut t) as usize;
            let title = String::from_utf16_lossy(&t[..n]);
            return if title.is_empty() { "Desktop".into() } else { title };
        }
        pretty(&stem)
    }
}

fn pretty(stem: &str) -> String {
    match stem.to_ascii_lowercase().as_str() {
        "explorer" => "File Explorer".into(),
        "msedge" => "Edge".into(),
        "chrome" => "Chrome".into(),
        "firefox" => "Firefox".into(),
        "code" => "VS Code".into(),
        "windowsterminal" | "wt" => "Terminal".into(),
        "searchhost" | "searchapp" => "Search".into(),
        "startmenuexperiencehost" => "Start".into(),
        "spotify" => "Spotify".into(),
        "claude" => "Claude".into(),
        _ => {
            let s = stem.replace(['-', '_'], " ");
            let mut c = s.chars();
            c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or(s)
        }
    }
}

unsafe extern "system" fn on_foreground(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    // Our own panel taking focus shouldn't rename the "current app".
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == GetCurrentProcessId() {
        return;
    }
    let name = app_name(hwnd);
    with_all(|b| {
        if b.app != name {
            b.app = name.clone();
            b.render();
        }
    });
}

// ---------------------------------------------------------------- clicks

fn open(uri: &str) {
    let wide: Vec<u16> = uri.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        ShellExecuteW(None, w!("open"), PCWSTR(wide.as_ptr()), None, None, SW_SHOWNORMAL);
    }
}

/// Press Win (+ optional key), e.g. Win alone opens Start, Win+N the notification center.
fn win_key(extra: Option<u8>) {
    unsafe {
        let up = KEYEVENTF_KEYUP;
        keybd_event(VK_LWIN.0 as u8, 0, KEYBD_EVENT_FLAGS(0), 0);
        if let Some(k) = extra {
            keybd_event(k, 0, KEYBD_EVENT_FLAGS(0), 0);
            keybd_event(k, 0, up, 0);
        }
        keybd_event(VK_LWIN.0 as u8, 0, up, 0);
    }
}

/// Where a bar sits (for the panel that opens under it): right edge, top, scale.
type Anchor = (i32, i32, f32);

/// Press a key combo: modifiers down, key down/up, modifiers up.
fn combo(mods: &[u16], key: u16) {
    unsafe {
        let up = KEYEVENTF_KEYUP;
        for m in mods {
            keybd_event(*m as u8, 0, KEYBD_EVENT_FLAGS(0), 0);
        }
        keybd_event(key as u8, 0, KEYBD_EVENT_FLAGS(0), 0);
        keybd_event(key as u8, 0, up, 0);
        for m in mods.iter().rev() {
            keybd_event(*m as u8, 0, up, 0);
        }
    }
}

/// (current index, count) of the virtual desktops, read from the registry (no polling: only on click).
fn desktops() -> Option<(usize, usize)> {
    use windows::Win32::System::Registry::*;
    unsafe {
        let mut key = HKEY::default();
        let path = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\VirtualDesktops");
        if RegOpenKeyExW(HKEY_CURRENT_USER, path, 0, KEY_READ, &mut key).is_err() {
            return None;
        }
        let read = |name: PCWSTR| -> Option<Vec<u8>> {
            let mut len = 0u32;
            RegQueryValueExW(key, name, None, None, None, Some(&mut len)).ok().ok()?;
            let mut buf = vec![0u8; len as usize];
            RegQueryValueExW(key, name, None, None, Some(buf.as_mut_ptr()), Some(&mut len)).ok().ok()?;
            buf.truncate(len as usize);
            Some(buf)
        };
        let ids = read(w!("VirtualDesktopIDs"));
        let cur = read(w!("CurrentVirtualDesktop"));
        let _ = RegCloseKey(key);
        let (ids, cur) = (ids?, cur?);
        if cur.len() < 16 || ids.len() < 16 || ids.len() % 16 != 0 {
            return None;
        }
        let idx = ids.chunks(16).position(|c| c == &cur[..16])?;
        Some((idx, ids.len() / 16))
    }
}

/// Step to the next (or previous) desktop; from the last one go round to the first (and back).
fn step_desktop(forward: bool) {
    let key = if forward { VK_RIGHT.0 } else { VK_LEFT.0 };
    let wrap = match desktops() {
        Some((i, n)) if n > 1 && ((forward && i + 1 == n) || (!forward && i == 0)) => Some(n - 1),
        _ => None,
    };
    match wrap {
        None => combo(&[VK_CONTROL.0, VK_LWIN.0], key),
        Some(n) => {
            // Go the other way n-1 times, with a short pause so Windows doesn't drop presses.
            let opposite = if forward { VK_LEFT.0 } else { VK_RIGHT.0 };
            std::thread::spawn(move || {
                for _ in 0..n {
                    combo(&[VK_CONTROL.0, VK_LWIN.0], opposite);
                    std::thread::sleep(std::time::Duration::from_millis(220));
                }
            });
        }
    }
}

/// Right-click: the "back" version of a button (previous desktop).
fn click_back(h: BarHit) {
    if h == BarHit::SwitchDesk {
        step_desktop(false);
    } else if h == BarHit::SwitchWin {
        crate::dock::cycle_windows(false);
    }
}

fn click(h: BarHit, anchor: Anchor) {
    match h {
        BarHit::TaskView => combo(&[VK_LWIN.0], VK_TAB.0),
        BarHit::SwitchWin => crate::dock::cycle_windows(true),
        BarHit::SwitchDesk => step_desktop(true),
        BarHit::NewDesk => combo(&[VK_CONTROL.0, VK_LWIN.0], VK_D.0),
        BarHit::Logo => win_key(None),
        BarHit::Clock => win_key(Some(VK_N.0 as u8)),
        BarHit::Wifi => open("ms-availablenetworks:"),
        BarHit::Battery => open("ms-settings:batterysaver"),
        BarHit::Volume | BarHit::Bluetooth | BarHit::Brightness => crate::popover::toggle(anchor.0, anchor.1, anchor.2),
    }
}

fn xy(lp: LPARAM) -> (i32, i32) {
    (lp.0 as i16 as i32, (lp.0 >> 16) as i16 as i32)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEMOVE => {
            let (mx, my) = xy(lp);
            with_hwnd(hwnd, |b| {
                if !b.tracking {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                    b.tracking = true;
                }
                let h = b.hit_test(mx, my);
                if h != b.hover {
                    b.hover = h;
                    if h == Some(BarHit::Volume) {
                        b.vol = controls::volume();
                    }
                    b.render();
                }
            });
            LRESULT(0)
        }
        m if m == windows::Win32::UI::Controls::WM_MOUSELEAVE => {
            with_hwnd(hwnd, |b| {
                b.tracking = false;
                if b.hover.take().is_some() {
                    b.render();
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (mx, my) = xy(lp);
            if let Some((Some(h), anchor)) = with_hwnd(hwnd, |b| (b.hit_test(mx, my), (b.rect.right, b.rect.top, b.scale))) {
                click(h, anchor);
            }
            crate::island::raise();
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let (mx, my) = xy(lp);
            if let Some(Some(h)) = with_hwnd(hwnd, |b| b.hit_test(mx, my)) {
                click_back(h);
            }
            crate::island::raise();
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = (wp.0 >> 16) as i16 as f32 / 120.0;
            with_hwnd(hwnd, |b| match b.hover {
                Some(BarHit::Volume) => {
                    let (v, _) = b.vol.unwrap_or((0.0, false));
                    let nv = (v + delta * 0.04).clamp(0.0, 1.0);
                    controls::set_volume(nv);
                    b.vol = Some((nv, false));
                    b.render();
                }
                Some(BarHit::Brightness) => {
                    if let Some(v) = controls::brightness() {
                        controls::set_brightness((v + delta * 0.05).clamp(0.0, 1.0));
                    }
                }
                _ => {}
            });
            LRESULT(0)
        }
        m if m == WM_CONTROLS => {
            with_all(|b| b.render());
            crate::popover::on_controls();
            LRESULT(0)
        }
        // Clicking the bar must not activate it or lift it above the island.
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        // Whatever asks to move the bar in the stacking order, keep it just below the island.
        WM_WINDOWPOSCHANGING => {
            let pos = &mut *(lp.0 as *mut WINDOWPOS);
            if pos.flags.0 & SWP_NOZORDER.0 == 0 {
                if let Some(island) = with_hwnd(hwnd, |b| b.rect).and_then(crate::island::hwnd_for) {
                    pos.hwndInsertAfter = island;
                }
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wp.0 == TIMER_CLOCK {
                with_hwnd(hwnd, |b| b.refresh_all());
                arm_clock(hwnd);
            } else if wp.0 == TIMER_DISPLAY {
                let _ = KillTimer(hwnd, TIMER_DISPLAY);
                sync_monitors();
            }
            LRESULT(0)
        }
        // Plugging in / unplugging: update the battery right away.
        WM_POWERBROADCAST => {
            with_hwnd(hwnd, |b| {
                b.battery = read_battery();
                b.render();
            });
            LRESULT(1)
        }
        WM_DISPLAYCHANGE | WM_DPICHANGED => {
            // Every bar gets this; only the core bar does the work (it may add/remove the others).
            if with_hwnd(hwnd, |b| b.core) == Some(true) {
                sync_monitors();
                SetTimer(hwnd, TIMER_DISPLAY, 800, None); // the new scale can arrive a moment late
            }
            LRESULT(0)
        }
        WM_APPBAR => {
            match wp.0 {
                ABN_FULLSCREENAPP => {
                    let fullscreen = lp.0 != 0;
                    let _ = ShowWindow(hwnd, if fullscreen { SW_HIDE } else { SW_SHOWNOACTIVATE });
                    if !fullscreen {
                        let _ = SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                    }
                    // A fullscreen app on this display: this display's dock steps aside too
                    // (and the island, if it is the primary display).
                    if let Some((core, rect)) = with_hwnd(hwnd, |b| (b.core, b.rect)) {
                        let _ = core;
                        crate::island::on_fullscreen(rect, fullscreen);
                        crate::dock::set_suspended_on(rect, fullscreen);
                    }
                    if !fullscreen {
                        crate::island::raise();
                    }
                }
                ABN_POSCHANGED => {
                    with_hwnd(hwnd, |b| b.reserve());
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
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

