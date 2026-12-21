//! Claude page: a launch button plus your real 5-hour and weekly usage limits.
//!
//! Numbers come from Anthropic's usage endpoint (the one behind Claude's Usage page), using
//! the sign-in token Claude Code already keeps in `~/.claude/.credentials.json`.
//! - Read-only: one GET request. The token is only held in memory for that request.
//! - We never refresh the token ourselves (that could sign Claude Code out). If it has
//!   expired, the page says so; using Claude Code once renews it.
//! - The endpoint is unofficial, so it may change. Failures show the HTTP status.
//!
//! Cost: a background thread asks every 5 minutes, and again when you open this page
//! (never more than once per 30 s). Native WinHTTP, no extra libraries.

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Networking::WinHttp::*;
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, SW_SHOWNORMAL, WM_APP};

use crate::ui::{spark_icon, Ctx, Hit, ACCENT};

pub const WM_USAGE: u32 = WM_APP + 2;

const BTN: (f32, f32, f32) = (12.0, 12.0, 40.0); // x, y, size (dp)
const POLL: Duration = Duration::from_secs(300);
const MIN_GAP: Duration = Duration::from_secs(30);

/// One usage window: percent used (0-100) and when it resets (epoch seconds).
#[derive(Clone, Copy, PartialEq)]
pub struct Window {
    pub pct: f32,
    pub resets_at: u64,
}

#[derive(Clone, PartialEq)]
pub enum LimitState {
    Loading,
    /// No Claude Code credentials file on this PC.
    NoLogin,
    /// Token expired; Claude Code renews it when used.
    Expired,
    Error(String),
    Ok { five_hour: Option<Window>, week: Option<Window> },
}

static LATEST: Mutex<LimitState> = Mutex::new(LimitState::Loading);
static REFRESH: OnceLock<Sender<()>> = OnceLock::new();

pub fn latest() -> LimitState {
    LATEST.lock().map(|g| g.clone()).unwrap_or(LimitState::Loading)
}

/// Ask for a fresh reading (rate-limited in the background thread).
pub fn refresh() {
    if let Some(tx) = REFRESH.get() {
        let _ = tx.send(());
    }
}

/// Open the Claude desktop app (falls back to the website).
pub fn launch() {
    unsafe {
        let r = ShellExecuteW(None, w!("open"), w!("claude://"), None, None, SW_SHOWNORMAL);
        if (r.0 as isize) <= 32 {
            ShellExecuteW(None, w!("open"), w!("https://claude.ai"), None, None, SW_SHOWNORMAL);
        }
    }
}

// ------------------------------------------------------------------ drawing

pub fn hit(lx: f32, ly: f32) -> Option<Hit> {
    (lx >= BTN.0 && lx <= BTN.0 + BTN.2 && ly >= BTN.1 && ly <= BTN.1 + BTN.2).then_some(Hit::Claude)
}

fn fmt_left(secs: u64) -> String {
    let (d, h, m) = (secs / 86400, secs / 3600 % 24, secs / 60 % 60);
    if d > 0 {
        format!("{d}d {h}h")
    } else if h > 0 {
        format!("{h}h {m}m")
    } else {
        format!("{m}m")
    }
}

fn bar_color(pct: f32) -> [u8; 4] {
    if pct >= 90.0 {
        [255, 69, 58, 255]
    } else if pct >= 75.0 {
        [255, 159, 10, 255]
    } else {
        [ACCENT[0], ACCENT[1], ACCENT[2], 255]
    }
}

/// "5h  37%  ·  resets in 2h 13m" plus a bar, at baseline `base` dp.
fn row(c: &mut Ctx, label: &str, win: Option<Window>, base: f32) {
    let t = now();
    let line = match win {
        Some(w) => format!("{label}  {:.0}%  ·  resets in {}", w.pct, fmt_left(w.resets_at.saturating_sub(t))),
        None => format!("{label}  no data"),
    };
    if c.fits(base + 3.0) {
        c.text(&line, 60.0, base, 11.0, [235, 235, 240], 1.0, 148.0);
    }
    if c.fits(base + 9.0) {
        c.rrect(60.0, base + 4.0, 148.0, 4.0, 2.0, [255, 255, 255, 30]);
        if let Some(w) = win {
            let f = (w.pct / 100.0).clamp(0.02, 1.0);
            c.rrect(60.0, base + 4.0, 148.0 * f, 4.0, 2.0, bar_color(w.pct));
        }
    }
}

pub fn draw(c: &mut Ctx, u: &LimitState, hover: Option<Hit>) {
    // Launch button.
    if c.fits(52.0) {
        let lift = if hover == Some(Hit::Claude) { 30 } else { 0 };
        c.rrect(BTN.0, BTN.1, BTN.2, BTN.2, 10.0, [58 + lift, 40 + lift / 2, 34 + lift / 2, 255]);
        let (cx, cy) = c.pt(BTN.0 + BTN.2 / 2.0, BTN.1 + BTN.2 / 2.0);
        if let Some(p) = spark_icon(cx, cy, 3.5 * c.s, 11.0 * c.s) {
            c.stroke(&p, 2.4, [ACCENT[0], ACCENT[1], ACCENT[2], 255], false);
        }
    }

    let message = |c: &mut Ctx, title: &str, sub: &str| {
        if c.fits(28.0) {
            c.text(title, 60.0, 26.0, 13.0, [255, 255, 255], 1.0, 148.0);
        }
        if c.fits(42.0) {
            c.text(sub, 60.0, 42.0, 11.0, [160, 160, 165], 1.0, 148.0);
        }
    };

    match u {
        LimitState::Loading => message(c, "Checking limits…", ""),
        LimitState::NoLogin => message(c, "Not signed in", "Run Claude Code once to sign in"),
        LimitState::Expired => message(c, "Login expired", "Use Claude Code once to renew"),
        LimitState::Error(e) => message(c, "Couldn't read limits", e),
        LimitState::Ok { five_hour, week } => {
            row(c, "5h", *five_hour, 22.0);
            row(c, "Week", *week, 43.0);
        }
    }
}

// ------------------------------------------------------------------ fetching

pub fn start(hwnd: isize) {
    let (tx, rx) = channel();
    let _ = REFRESH.set(tx);
    std::thread::spawn(move || {
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
        }
        let mut last = LimitState::Loading;
        loop {
            let started = Instant::now();
            let state = fetch_state();
            if state != last {
                if let Ok(mut g) = LATEST.lock() {
                    *g = state.clone();
                }
                last = state;
                unsafe {
                    let _ = PostMessageW(HWND(hwnd as *mut _), WM_USAGE, WPARAM(0), LPARAM(0));
                }
            }
            // Sleep until the next poll, or until the island asks for a refresh.
            if rx.recv_timeout(POLL).is_ok() {
                let since = started.elapsed();
                if since < MIN_GAP {
                    std::thread::sleep(MIN_GAP - since);
                }
                while rx.try_recv().is_ok() {}
            }
        }
    });
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn credentials_path() -> Option<PathBuf> {
    let base = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join(".claude")))?;
    Some(base.join(".credentials.json"))
}

fn fetch_state() -> LimitState {
    let Some(text) = credentials_path().and_then(|p| std::fs::read_to_string(p).ok()) else {
        return LimitState::NoLogin;
    };
    let Some(token) = str_after(&text, "\"accessToken\":\"") else { return LimitState::NoLogin };
    let expires_ms = num_after(&text, "\"expiresAt\":");
    if expires_ms != 0 && expires_ms / 1000 <= now() {
        return LimitState::Expired;
    }
    match http_get(token) {
        Ok((200, body)) => parse_usage(&body),
        Ok((401 | 403, _)) => LimitState::Expired,
        Ok((code, _)) => LimitState::Error(format!("HTTP {code}")),
        Err(e) => LimitState::Error(e),
    }
}

fn parse_usage(body: &str) -> LimitState {
    let five_hour = window(body, "five_hour");
    let week = window(body, "seven_day");
    if five_hour.is_none() && week.is_none() {
        return LimitState::Error("no usage data".into());
    }
    LimitState::Ok { five_hour, week }
}

/// Pull `"name":{"utilization":N,"resets_at":"..."}` out of the response.
fn window(body: &str, name: &str) -> Option<Window> {
    let key = format!("\"{name}\":");
    let rest = body[body.find(&key)? + key.len()..].trim_start();
    if !rest.starts_with('{') {
        return None; // null
    }
    let obj = &rest[..rest.find('}')?];
    let util = obj.find("\"utilization\":").map(|i| &obj[i + 14..])?;
    let num: String = util.trim_start().chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
    let pct: f32 = num.parse().ok()?;
    let resets_at = str_after(obj, "\"resets_at\":\"").and_then(parse_iso)?;
    Some(Window { pct, resets_at })
}

/// One HTTPS GET to the usage endpoint. Returns (status, body).
fn http_get(token: &str) -> Result<(u32, String), String> {
    struct Handle(*mut c_void);
    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = WinHttpCloseHandle(self.0);
                }
            }
        }
    }
    let ok = |h: Handle, what: &str| if h.0.is_null() { Err(format!("{what} failed")) } else { Ok(h) };

    unsafe {
        let session = ok(
            Handle(WinHttpOpen(w!("my-windows/0.1"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0)),
            "open",
        )?;
        let _ = WinHttpSetTimeouts(session.0, 5000, 5000, 5000, 8000);
        let conn = ok(Handle(WinHttpConnect(session.0, w!("api.anthropic.com"), 443, 0)), "connect")?;
        let req = ok(
            Handle(WinHttpOpenRequest(
                conn.0,
                w!("GET"),
                w!("/api/oauth/usage"),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                WINHTTP_FLAG_SECURE,
            )),
            "request",
        )?;

        let headers = format!(
            "Authorization: Bearer {token}\r\nanthropic-beta: oauth-2025-04-20\r\nAccept: application/json\r\n"
        );
        let wide: Vec<u16> = headers.encode_utf16().collect();
        WinHttpSendRequest(req.0, Some(&wide), None, 0, 0, 0).map_err(|_| "network error".to_string())?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut()).map_err(|_| "no response".to_string())?;

        let mut status: u32 = 0;
        let mut len = std::mem::size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut c_void),
            &mut len,
            std::ptr::null_mut(),
        )
        .map_err(|_| "bad response".to_string())?;

        let mut body = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let mut read = 0u32;
            if WinHttpReadData(req.0, buf.as_mut_ptr() as *mut c_void, buf.len() as u32, &mut read).is_err() || read == 0 {
                break;
            }
            body.extend_from_slice(&buf[..read as usize]);
            if body.len() > 256 * 1024 {
                break;
            }
        }
        Ok((status, String::from_utf8_lossy(&body).into_owned()))
    }
}

// ------------------------------------------------------------------ tiny parsers

/// The text right after `key`, up to the next quote.
fn str_after<'a>(s: &'a str, key: &str) -> Option<&'a str> {
    let i = s.find(key)? + key.len();
    let rest = &s[i..];
    Some(&rest[..rest.find('"')?])
}

/// The integer right after `key` (0 if missing).
fn num_after(s: &str, key: &str) -> u64 {
    let Some(i) = s.find(key) else { return 0 };
    s[i + key.len()..].bytes().take_while(u8::is_ascii_digit).fold(0u64, |n, d| n * 10 + (d - b'0') as u64)
}

/// "2026-12-21T17:46:03.123456+00:00" (or ...Z) -> epoch seconds.
fn parse_iso(s: &str) -> Option<u64> {
    if s.len() < 19 {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, m, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
    let (hh, mm, ss) = (n(11..13)?, n(14..16)?, n(17..19)?);
    // Days since 1970-01-01 (Howard Hinnant's algorithm).
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let mut secs = days * 86400 + hh * 3600 + mm * 60 + ss;

    // Optional fraction, then optional "+hh:mm" / "-hh:mm" offset.
    let tail = &s[19..];
    let tail = tail.strip_prefix('.').map_or(tail, |t| t.trim_start_matches(|c: char| c.is_ascii_digit()));
    if let Some(sign) = tail.chars().next().filter(|c| *c == '+' || *c == '-') {
        let off = |a: usize, b: usize| tail.get(a..b).and_then(|x| x.parse::<i64>().ok());
        if let (Some(oh), Some(om)) = (off(1, 3), off(4, 6)) {
            let offset = oh * 3600 + om * 60;
            secs -= if sign == '+' { offset } else { -offset };
        }
    }
    u64::try_from(secs).ok()
}
