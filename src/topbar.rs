//! Top bar: a slim bar across the main screen, like the macOS menu bar.
//!
//! Left: a logo button (opens Start) and the name of the app in front.
//! Right: Wi-Fi, battery, and the date/time. Click them to open the matching Windows panel.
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

use tiny_skia::{Color, Paint, Rect, Transform};
use windows::core::{w, Result, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::NetworkManagement::WiFi::*;
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    keybd_event, TrackMouseEvent, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, TME_LEAVE, TRACKMOUSEEVENT, VK_LWIN, VK_N,
};
use windows::Win32::UI::Shell::{
    SHAppBarMessage, ShellExecuteW, ABE_TOP, ABM_ACTIVATE, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS,
    ABM_WINDOWPOSCHANGED, APPBARDATA,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::canvas::Canvas;
use crate::text::TextRenderer;
use crate::ui::{arc_path, Ctx, BAR_H};

const WM_APPBAR: u32 = WM_APP + 3;
const ABN_POSCHANGED: usize = 1;
const ABN_FULLSCREENAPP: usize = 2;
const TIMER_CLOCK: usize = 1;
const CLOCK_24H: bool = true;

/// Dark, slightly see-through bar.
const BG: [u8; 4] = [10, 10, 12, 222];

#[derive(Clone, Copy, PartialEq)]
enum BarHit {
    Logo,
    Wifi,
    Battery,
    Clock,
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
    scale: f32,
    canvas: Canvas,
    text: Option<Rc<RefCell<TextRenderer>>>,
    hook: HWINEVENTHOOK,
    app: String,
    clock: String,
    battery: Option<Battery>,
    wifi: Wifi,
    hover: Option<BarHit>,
    tracking: bool,
    /// Clickable areas from the last draw, in canvas pixels.
    hits: Vec<([f32; 4], BarHit)>,
}

thread_local! {
    static BAR: RefCell<Option<Bar>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Bar) -> R) -> Option<R> {
    BAR.with(|b| b.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

fn screen_width() -> i32 {
    unsafe { GetSystemMetrics(SM_CXSCREEN) }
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

        let scale = GetDpiForSystem() as f32 / 96.0;
        let (sw, bh) = (screen_width(), (BAR_H * scale).round() as i32);
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class,
            w!("my-windows top bar"),
            WS_POPUP,
            0,
            0,
            sw,
            bh,
            None,
            None,
            hinst,
            None,
        )?;

        let canvas = Canvas::new(hwnd, sw, bh)?;
        let hook = SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(on_foreground), 0, 0, WINEVENT_OUTOFCONTEXT);

        BAR.with(|b| {
            *b.borrow_mut() = Some(Bar {
                hwnd,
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
                hits: Vec::new(),
            });
        });

        // Reserve the strip at the top of the screen.
        let mut abd = appbar_data(hwnd);
        abd.uCallbackMessage = WM_APPBAR;
        SHAppBarMessage(ABM_NEW, &mut abd);
        with(|b| b.reserve());

        with(|b| b.refresh_all());
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        arm_clock(hwnd);
    }
    Ok(())
}

/// Give the reserved screen space back (call when the app quits).
pub fn shutdown() {
    with(|b| unsafe {
        let mut abd = appbar_data(b.hwnd);
        SHAppBarMessage(ABM_REMOVE, &mut abd);
        let _ = UnhookWinEvent(b.hook);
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
            let (sw, bh) = (screen_width(), (BAR_H * self.scale).round() as i32);
            let _ = self.canvas.resize(sw, bh);
            let mut abd = appbar_data(self.hwnd);
            abd.rc = RECT { left: 0, top: 0, right: sw, bottom: bh };
            SHAppBarMessage(ABM_QUERYPOS, &mut abd);
            abd.rc.bottom = abd.rc.top + bh;
            SHAppBarMessage(ABM_SETPOS, &mut abd);
            let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, abd.rc.left, abd.rc.top, sw, bh, SWP_NOACTIVATE);
        }
        self.render();
        crate::island::raise(); // the island must stay above the bar
    }

    fn refresh_all(&mut self) {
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

        // Background + hairline along the bottom edge.
        let mut p = Paint::default();
        p.set_color(Color::from_rgba8(BG[0], BG[1], BG[2], BG[3]));
        if let Some(r) = Rect::from_xywh(0.0, 0.0, wpx, hpx) {
            pm.fill_rect(r, &p, Transform::identity(), None);
        }
        p.set_color(Color::from_rgba8(255, 255, 255, 34));
        if let Some(r) = Rect::from_xywh(0.0, hpx - s.max(1.0), wpx, s.max(1.0)) {
            pm.fill_rect(r, &p, Transform::identity(), None);
        }

        let mut guard = self.text.as_ref().map(|t| t.borrow_mut());
        let mut c = Ctx { pm: &mut pm, text: guard.as_deref_mut(), logo: None, x: 0.0, y: 0.0, w: wpx, h: hpx, s, fade: 1.0 };
        let total_w = wpx / s; // dp
        let mid = BAR_H / 2.0;
        let base = mid + 4.6; // text baseline for ~13 dp text
        let mut hits: Vec<([f32; 4], BarHit)> = Vec::new();
        let mut hit = |c: &Ctx, lx0: f32, lx1: f32, h: BarHit| {
            let (x0, y0) = c.pt(lx0, 4.0);
            let (x1, y1) = c.pt(lx1, BAR_H - 4.0);
            hits.push(([x0, y0, x1, y1], h));
        };
        let hov = self.hover;
        let backdrop = |c: &mut Ctx, lx0: f32, lx1: f32, h: BarHit| {
            if hov == Some(h) {
                c.rrect(lx0, 4.0, lx1 - lx0, BAR_H - 8.0, 6.0, [255, 255, 255, 30]);
            }
        };

        // ---- left: logo + app name ----
        backdrop(&mut c, 8.0, 34.0, BarHit::Logo);
        hit(&c, 8.0, 34.0, BarHit::Logo);
        let (lx, ly, sq, gap) = (15.0, mid - 5.6, 5.0, 1.2);
        for (dx, dy) in [(0.0, 0.0), (sq + gap, 0.0), (0.0, sq + gap), (sq + gap, sq + gap)] {
            c.rrect(lx + dx, ly + dy, sq, sq, 1.0, [255, 255, 255, 235]);
        }
        let app = self.app.clone();
        c.text(&app, 42.0, base, 13.0, [255, 255, 255], 1.0, (total_w * 0.3).max(120.0));

        // ---- right: clock, battery, wifi (laid out right to left) ----
        let mut x = total_w - 14.0;

        let clock = self.clock.clone();
        let cw = c.text_width(&clock, 13.0);
        backdrop(&mut c, x - cw - 8.0, x + 8.0, BarHit::Clock);
        hit(&c, x - cw - 8.0, x + 8.0, BarHit::Clock);
        c.text(&clock, x - cw, base, 13.0, [245, 245, 247], 1.0, cw + 8.0);
        x -= cw + 22.0;

        if let Some(b) = self.battery {
            let label = format!("{}%", b.percent);
            let tw = c.text_width(&label, 12.0);
            let icon_w = 25.0;
            let group = icon_w + 5.0 + tw;
            backdrop(&mut c, x - group - 8.0, x + 8.0, BarHit::Battery);
            hit(&c, x - group - 8.0, x + 8.0, BarHit::Battery);
            draw_battery(&mut c, x - group, mid, b);
            c.text(&label, x - tw, base - 0.4, 12.0, [245, 245, 247], 1.0, tw + 8.0);
            x -= group + 22.0;
        }

        if self.wifi != Wifi::None {
            let wf = 18.0;
            backdrop(&mut c, x - wf - 8.0, x + 8.0, BarHit::Wifi);
            hit(&c, x - wf - 8.0, x + 8.0, BarHit::Wifi);
            draw_wifi(&mut c, x - wf / 2.0, mid + 5.5, self.wifi);
        }

        drop(guard);
        self.hits = hits;
        self.canvas.present(pm);
    }
}

fn draw_battery(c: &mut Ctx, lx: f32, mid: f32, b: Battery) {
    let (w, h) = (22.0, 11.0);
    let top = mid - h / 2.0;
    // Outline + nub.
    let (x, y) = c.pt(lx + 0.5, top + 0.5);
    let s = c.s;
    if let Some(p) = crate::draw::rounded_rect(x, y, (w - 1.0) * s, (h - 1.0) * s, 3.2 * s) {
        c.stroke(&p, 1.1, [255, 255, 255, 140], false);
    }
    c.rrect(lx + w + 0.8, mid - 2.2, 1.8, 4.4, 0.9, [255, 255, 255, 120]);
    // Fill.
    let color = if b.charging {
        [52, 199, 89, 255]
    } else if b.percent <= 15 {
        [255, 69, 58, 255]
    } else {
        [255, 255, 255, 235]
    };
    let inner = (w - 4.0) * (b.percent as f32 / 100.0).clamp(0.04, 1.0);
    c.rrect(lx + 2.0, top + 2.0, inner, h - 4.0, 1.6, color);
}

/// Three arcs and a dot, lit according to signal strength.
fn draw_wifi(c: &mut Ctx, cx_dp: f32, base_dp: f32, state: Wifi) {
    let lit = match state {
        Wifi::Connected(q) => 1 + (q.min(99) / 34) as usize, // 1..=3
        _ => 0,
    };
    let (cx, cy) = c.pt(cx_dp, base_dp);
    let s = c.s;
    let half = std::f32::consts::FRAC_PI_4 * 1.05;
    let up = -std::f32::consts::FRAC_PI_2;
    for (i, r) in [4.2f32, 7.4, 10.6].iter().enumerate() {
        let a = if i < lit { 235 } else { 70 };
        if let Some(p) = arc_path(cx, cy, r * s, up - half, half * 2.0) {
            c.stroke(&p, 1.4, [255, 255, 255, a], false);
        }
    }
    let a = if lit > 0 { 235 } else { 70 };
    c.rrect(cx_dp - 1.3, base_dp - 1.3, 2.6, 2.6, 1.3, [255, 255, 255, a]);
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
    let name = app_name(hwnd);
    with(|b| {
        if b.app != name {
            b.app = name;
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

fn click(h: BarHit) {
    match h {
        BarHit::Logo => win_key(None),
        BarHit::Clock => win_key(Some(VK_N.0 as u8)),
        BarHit::Wifi => open("ms-availablenetworks:"),
        BarHit::Battery => open("ms-settings:batterysaver"),
    }
}

fn xy(lp: LPARAM) -> (i32, i32) {
    (lp.0 as i16 as i32, (lp.0 >> 16) as i16 as i32)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEMOVE => {
            let (mx, my) = xy(lp);
            with(|b| {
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
                    b.render();
                }
            });
            LRESULT(0)
        }
        m if m == windows::Win32::UI::Controls::WM_MOUSELEAVE => {
            with(|b| {
                b.tracking = false;
                if b.hover.take().is_some() {
                    b.render();
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (mx, my) = xy(lp);
            if let Some(Some(h)) = with(|b| b.hit_test(mx, my)) {
                click(h);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wp.0 == TIMER_CLOCK {
                with(|b| b.refresh_all());
                arm_clock(hwnd);
            }
            LRESULT(0)
        }
        // Plugging in / unplugging: update the battery right away.
        WM_POWERBROADCAST => {
            with(|b| {
                b.battery = read_battery();
                b.render();
            });
            LRESULT(1)
        }
        WM_DISPLAYCHANGE => {
            with(|b| b.reserve());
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
                    crate::island::set_visible(!fullscreen);
                    if !fullscreen {
                        crate::island::raise();
                    }
                }
                ABN_POSCHANGED => {
                    with(|b| b.reserve());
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

