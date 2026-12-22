//! AI page: pick Claude, Codex or Antigravity (gear button); a launch button plus that tool's
//! real 5-hour and weekly usage limits.
//!
//! Where the numbers come from (all read-only, one request every few minutes, and again when
//! you open the page, never more than once per 30 s; the token is only held in memory):
//! - Claude: Anthropic's usage endpoint, with the sign-in token Claude Code keeps in
//!   `~/.claude/.credentials.json`.
//! - Codex: ChatGPT's usage endpoint, with the sign-in token the Codex CLI keeps in
//!   `~/.codex/auth.json` (or `$CODEX_HOME`).
//! - Antigravity: Google offers no token-based usage API, so this asks its own supported
//!   command, `agy usage --json` (Antigravity CLI 1.5.22+, signed in), and reads the answer.
//! We never refresh a token ourselves (that could sign the tool out): if it has expired the
//! page says so, and using the tool once renews it. These endpoints are unofficial and may
//! change; failures show a short reason. Native WinHTTP for the web calls.

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, AtomicU8, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tiny_skia::{PathBuilder, Pixmap};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Networking::WinHttp::*;
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, SW_SHOWNORMAL, WM_APP};

use crate::ui::{Ctx, Hit, ACCENT};

pub const WM_USAGE: u32 = WM_APP + 2;

const BTN: (f32, f32, f32) = (18.0, 31.0, 46.0); // x, y, size (dp)
const TEXT_X: f32 = 84.0;
const TEXT_W: f32 = 176.0;
const MIN_GAP: Duration = Duration::from_secs(30);
/// Settings (gear) button, top left corner of the page: x, y, w, h (dp).
const GEAR: (f32, f32, f32, f32) = (9.0, 5.0, 24.0, 24.0);

// ------------------------------------------------------------------ which tool

/// The AI tool this page shows (picked with the gear button, remembered between runs).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Tool {
    Claude,
    Codex,
    Antigravity,
}

impl Tool {
    pub const ALL: [Tool; 3] = [Tool::Claude, Tool::Codex, Tool::Antigravity];

    pub fn name(self) -> &'static str {
        match self {
            Tool::Claude => "Claude",
            Tool::Codex => "Codex",
            Tool::Antigravity => "Antigravity",
        }
    }

    fn id(self) -> &'static str {
        match self {
            Tool::Claude => "claude",
            Tool::Codex => "codex",
            Tool::Antigravity => "antigravity",
        }
    }

    fn from_u8(n: u8) -> Tool {
        Tool::ALL.get(n as usize).copied().unwrap_or(Tool::Claude)
    }

    /// Background of the launch button.
    fn tile(self) -> [u8; 3] {
        match self {
            Tool::Claude => [58, 40, 34],
            Tool::Codex => [32, 36, 58],
            Tool::Antigravity => [30, 40, 62],
        }
    }
}

/// Time between readings: the setting (Antigravity starts a process each time: at least 5 min).
fn poll_every(t: Tool) -> Duration {
    let m = poll_mins().max(if t == Tool::Antigravity { 5 } else { 1 });
    Duration::from_secs(m as u64 * 60)
}

/// The logos (96x96 PNGs from the LobeHub icon set), in `Tool::ALL` order.
pub fn logo_bytes() -> [&'static [u8]; 3] {
    [include_bytes!("../assets/ai-claude.png"), include_bytes!("../assets/ai-codex.png"), include_bytes!("../assets/ai-antigravity.png")]
}

static TOOL: AtomicU8 = AtomicU8::new(0);
static POLL_MINS: AtomicU8 = AtomicU8::new(5);
static HWND_ISLAND: AtomicIsize = AtomicIsize::new(0);

pub fn tool_index() -> usize {
    TOOL.load(Ordering::Relaxed) as usize % 3
}

pub fn tool() -> Tool {
    Tool::from_u8(TOOL.load(Ordering::Relaxed))
}

/// How often the limits are re-read, in minutes (setting).
pub fn poll_mins() -> u8 {
    POLL_MINS.load(Ordering::Relaxed)
}

pub fn set_poll_mins(m: u8) {
    POLL_MINS.store(m, Ordering::Relaxed);
    save_pref();
    if let Some(tx) = REFRESH.get() {
        let _ = tx.send(Msg::Refresh);
    }
}

fn pref_file() -> Option<PathBuf> {
    Some(crate::dock::app_dir()?.join("ai-settings.txt"))
}

fn load_pref() {
    let text = pref_file().and_then(|f| std::fs::read_to_string(f).ok()).unwrap_or_default();
    for line in text.lines() {
        match line.split_once('=') {
            Some(("tool", v)) => {
                if let Some(i) = Tool::ALL.iter().position(|t| t.id() == v.trim()) {
                    TOOL.store(i as u8, Ordering::Relaxed);
                }
            }
            Some(("poll", v)) => {
                if let Ok(m) = v.trim().parse::<u8>() {
                    POLL_MINS.store(m.clamp(1, 60), Ordering::Relaxed);
                }
            }
            _ => {}
        }
    }
}

fn save_pref() {
    if let Some(f) = pref_file() {
        let _ = std::fs::write(f, format!("tool={}\npoll={}\n", tool().id(), poll_mins()));
    }
}

/// Switch to another tool: remember it, show "checking" right away and read its limits now.
pub fn set_tool(t: Tool) {
    if t == tool() {
        return;
    }
    TOOL.store(Tool::ALL.iter().position(|x| *x == t).unwrap_or(0) as u8, Ordering::Relaxed);
    save_pref();
    if let Ok(mut g) = LATEST.lock() {
        *g = LimitState::Loading;
    }
    if let Some(tx) = REFRESH.get() {
        let _ = tx.send(Msg::Switch);
    }
    // Repaint the island now (new logo, "checking limits").
    unsafe {
        let h = HWND_ISLAND.load(Ordering::Relaxed);
        if h != 0 {
            let _ = PostMessageW(HWND(h as *mut _), WM_USAGE, WPARAM(0), LPARAM(0));
        }
    }
}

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
enum Msg {
    Refresh,
    Switch,
}
static REFRESH: OnceLock<Sender<Msg>> = OnceLock::new();

pub fn latest() -> LimitState {
    LATEST.lock().map(|g| g.clone()).unwrap_or(LimitState::Loading)
}

/// Ask for a fresh reading (rate-limited in the background thread).
pub fn refresh() {
    if let Some(tx) = REFRESH.get() {
        let _ = tx.send(Msg::Refresh);
    }
}

/// Open the chosen tool's desktop app (falls back to its website).
pub fn launch() {
    let (app, web) = match tool() {
        Tool::Claude => (w!("claude://"), w!("https://claude.ai")),
        Tool::Codex => (w!("codex://"), w!("https://chatgpt.com/codex")),
        Tool::Antigravity => (w!("antigravity://"), w!("https://antigravity.google")),
    };
    unsafe {
        let r = ShellExecuteW(None, w!("open"), app, None, None, SW_SHOWNORMAL);
        if (r.0 as isize) <= 32 {
            ShellExecuteW(None, w!("open"), web, None, None, SW_SHOWNORMAL);
        }
    }
}

// ------------------------------------------------------------------ drawing

pub fn hit(lx: f32, ly: f32) -> Option<Hit> {
    let inside = |r: (f32, f32, f32, f32)| lx >= r.0 && lx <= r.0 + r.2 && ly >= r.1 && ly <= r.1 + r.3;
    if inside(GEAR) {
        return Some(Hit::AiGear);
    }
    inside((BTN.0, BTN.1, BTN.2, BTN.2)).then_some(Hit::Claude)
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
        Some(w) if w.resets_at == 0 => format!("{label}  {:.0}%", w.pct), // no reset scheduled yet
        Some(w) => format!("{label}  {:.0}%  ·  resets in {}", w.pct, fmt_left(w.resets_at.saturating_sub(t))),
        None => format!("{label}  no data"),
    };
    if c.fits(base + 3.0) {
        c.text(&line, TEXT_X, base, 12.0, [235, 235, 240], 1.0, TEXT_W);
    }
    if c.fits(base + 12.0) {
        c.rrect(TEXT_X, base + 6.0, TEXT_W, 5.0, 2.5, [255, 255, 255, 30]);
        if let Some(w) = win {
            let f = (w.pct / 100.0).clamp(0.02, 1.0);
            c.rrect(TEXT_X, base + 6.0, TEXT_W * f, 5.0, 2.5, bar_color(w.pct));
        }
    }
}

/// The settings button: a filled gear (eight teeth, round hole) on a soft round hover plate.
fn gear(c: &mut Ctx, hot: bool) {
    use std::f32::consts::{PI, TAU};
    let (cx, cy) = c.pt(GEAR.0 + GEAR.2 / 2.0, GEAR.1 + GEAR.3 / 2.0);
    let k = c.s;
    if hot {
        c.rrect(GEAR.0, GEAR.1, GEAR.2, GEAR.3, GEAR.3 / 2.0, [255, 255, 255, 40]);
    }
    let col = [235, 235, 242, if hot { 255 } else { 190 }];
    let (ro, ri, rh) = (7.4f32 * k, 5.4f32 * k, 2.5f32 * k);
    let mut pb = PathBuilder::new();
    // Outline: 8 teeth, each a flat-topped trapezoid.
    let step = TAU / 8.0;
    let mut first = true;
    for i in 0..8 {
        let a = i as f32 * step - PI / 2.0;
        for (da, r) in [(-0.40, ri), (-0.19, ro), (0.19, ro), (0.40, ri)] {
            let (sn, cs) = (a + da * step).sin_cos();
            let (x, y) = (cx + cs * r, cy + sn * r);
            if first { pb.move_to(x, y); first = false; } else { pb.line_to(x, y); }
        }
    }
    pb.close();
    // Hole, wound the other way so it cuts out.
    for k in 0..16 {
        let a = -(k as f32) * TAU / 16.0;
        let (x, y) = (cx + a.cos() * rh, cy + a.sin() * rh);
        if k == 0 { pb.move_to(x, y); } else { pb.line_to(x, y); }
    }
    pb.close();
    if let Some(p) = pb.finish() {
        c.fill(&p, col);
    }
}

pub fn draw(c: &mut Ctx, u: &LimitState, hover: Option<Hit>, logos: &[Option<Pixmap>; 3]) {
    let tool = tool();
    if c.fits(GEAR.1 + GEAR.3) {
        gear(c, hover == Some(Hit::AiGear));
    }

    // Launch button.
    if c.fits(BTN.1 + BTN.2) {
        let lift = if hover == Some(Hit::Claude) { 24 } else { 0 };
        let [r, g, b] = tool.tile();
        c.rrect(BTN.0, BTN.1, BTN.2, BTN.2, 12.0, [r + lift, g + lift, b + lift, 255]);
        if let Some(img) = &logos[Tool::ALL.iter().position(|t| *t == tool).unwrap_or(0)] {
            c.image(img, BTN.0 + 8.0, BTN.1 + 8.0, 30.0, 1.0);
        }
    }

    let message = |c: &mut Ctx, title: &str, sub: &str| {
        if c.fits(54.0) {
            c.set_style(true, false);
            c.text(title, TEXT_X, 50.0, 14.0, [255, 255, 255], 1.0, TEXT_W);
            c.set_style(false, false);
        }
        if c.fits(72.0) {
            c.text(sub, TEXT_X, 68.0, 12.0, [160, 160, 165], 1.0, TEXT_W);
        }
    };

    match u {
        LimitState::Loading => message(c, "Checking limits…", ""),
        LimitState::NoLogin => message(
            c,
            "Not signed in",
            match tool {
                Tool::Claude => "Run claude in a terminal",
                Tool::Codex => "Run codex login",
                Tool::Antigravity => "Run agy login",
            },
        ),
        LimitState::Expired => message(
            c,
            "Login expired",
            match tool {
                Tool::Claude => "Open Claude Code to renew",
                Tool::Codex => "Open Codex to renew",
                Tool::Antigravity => "Run agy login again",
            },
        ),
        LimitState::Error(e) => message(c, "Couldn't read limits", e),
        LimitState::Ok { five_hour, week } => {
            row(c, "5h", *five_hour, 41.0);
            row(c, "Week", *week, 67.0);
        }
    }
}

// ------------------------------------------------------------------ fetching

pub fn start(hwnd: isize) {
    load_pref();
    HWND_ISLAND.store(hwnd, Ordering::Relaxed);
    let (tx, rx) = channel();
    let _ = REFRESH.set(tx);
    std::thread::spawn(move || {
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
        }
        let mut last = LimitState::Loading;
        loop {
            let started = Instant::now();
            let t = tool();
            let state = fetch_state(t);
            // The user may have switched tools while we were asking: drop this answer.
            if t == tool() && state != last {
                if let Ok(mut g) = LATEST.lock() {
                    *g = state.clone();
                }
                last = state;
                unsafe {
                    let _ = PostMessageW(HWND(hwnd as *mut _), WM_USAGE, WPARAM(0), LPARAM(0));
                }
            }
            // Sleep until the next poll, or until the island asks for a refresh.
            match rx.recv_timeout(poll_every(t)) {
                Ok(Msg::Switch) => {
                    last = LimitState::Loading; // the new tool's answer must always be shown
                    while rx.try_recv().is_ok() {}
                }
                Ok(Msg::Refresh) => {
                    let since = started.elapsed();
                    if since < MIN_GAP {
                        std::thread::sleep(MIN_GAP - since);
                    }
                    while rx.try_recv().is_ok() {}
                }
                Err(_) => {}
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

fn fetch_state(tool: Tool) -> LimitState {
    match tool {
        Tool::Claude => fetch_claude(),
        Tool::Codex => fetch_codex(),
        Tool::Antigravity => fetch_antigravity(),
    }
}

fn fetch_claude() -> LimitState {
    let Some(text) = credentials_path().and_then(|p| std::fs::read_to_string(p).ok()) else {
        return LimitState::NoLogin;
    };
    let Some(token) = str_after(&text, "\"accessToken\":\"") else { return LimitState::NoLogin };
    let expires_ms = num_after(&text, "\"expiresAt\":");
    if expires_ms != 0 && expires_ms / 1000 <= now() {
        return LimitState::Expired;
    }
    let headers = format!("Authorization: Bearer {token}\r\nanthropic-beta: oauth-2025-04-20\r\nAccept: application/json\r\n");
    match http_get("api.anthropic.com", "/api/oauth/usage", &headers) {
        Ok((200, body)) => parse_usage(&body),
        Ok((401 | 403, _)) => LimitState::Expired,
        Ok((code, _)) => LimitState::Error(format!("HTTP {code}")),
        Err(e) => LimitState::Error(e),
    }
}

// ------------------------------------------------------------------ Codex

fn codex_auth_path() -> Option<PathBuf> {
    let base = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join(".codex")))?;
    Some(base.join("auth.json"))
}

fn fetch_codex() -> LimitState {
    let Some(text) = codex_auth_path().and_then(|p| std::fs::read_to_string(p).ok()) else { return LimitState::NoLogin };
    let Ok(auth) = serde_json::from_str::<serde_json::Value>(&text) else { return LimitState::NoLogin };
    let Some(token) = auth.pointer("/tokens/access_token").and_then(|v| v.as_str()).filter(|t| !t.is_empty()) else {
        return LimitState::NoLogin; // signed in with an API key: no ChatGPT plan limits to show
    };
    let mut headers = format!("Authorization: Bearer {token}\r\nAccept: application/json\r\n");
    if let Some(id) = auth.pointer("/tokens/account_id").and_then(|v| v.as_str()).filter(|t| !t.is_empty()) {
        headers.push_str(&format!("ChatGPT-Account-Id: {id}\r\n"));
    }
    match http_get("chatgpt.com", "/backend-api/wham/usage", &headers) {
        Ok((200, body)) => parse_codex(&body),
        Ok((401 | 403, _)) => LimitState::Expired,
        Ok((code, _)) => LimitState::Error(format!("HTTP {code}")),
        Err(e) => LimitState::Error(e),
    }
}

/// `rate_limit.primary_window` / `secondary_window`: used_percent, limit_window_seconds, reset_at.
fn parse_codex(body: &str) -> LimitState {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(body) else { return LimitState::Error("bad response".into()) };
    let rl = v.get("rate_limit").unwrap_or(&v);
    let read = |key: &str| -> Option<(Window, u64)> {
        let w = rl.get(key)?;
        let pct = w.get("used_percent")?.as_f64()? as f32;
        let secs = w.get("limit_window_seconds").and_then(|x| x.as_u64()).unwrap_or(0);
        let resets_at = w
            .get("reset_at")
            .and_then(|x| x.as_u64())
            .or_else(|| w.get("reset_after_seconds").and_then(|x| x.as_u64()).map(|d| now() + d))?;
        Some((Window { pct, resets_at }, secs))
    };
    let (mut five_hour, mut week) = (None, None);
    for (i, key) in ["primary_window", "secondary_window"].iter().enumerate() {
        if let Some((win, secs)) = read(key) {
            // By length: up to 12 h is the short window, longer is the weekly one.
            let short = if secs > 0 { secs <= 12 * 3600 } else { i == 0 };
            if short {
                five_hour.get_or_insert(win);
            } else {
                week.get_or_insert(win);
            }
        }
    }
    if five_hour.is_none() && week.is_none() {
        return LimitState::Error("no usage data".into());
    }
    LimitState::Ok { five_hour, week }
}

// ------------------------------------------------------------------ Antigravity

/// Run `agy usage --json` (hidden window, 20 s limit) and return what it printed.
fn run_agy() -> Result<String, String> {
    use std::io::Read;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    let mut child = Command::new("cmd")
        .args(["/C", "agy", "usage", "--json"])
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| "agy not found".to_string())?;
    let mut out = child.stdout.take();
    let mut err = child.stderr.take();
    let reader = std::thread::spawn(move || {
        let (mut a, mut b) = (String::new(), String::new());
        if let Some(o) = out.as_mut() {
            let _ = o.take(1 << 20).read_to_string(&mut a);
        }
        if let Some(e) = err.as_mut() {
            let _ = e.take(1 << 16).read_to_string(&mut b);
        }
        (a, b)
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if start.elapsed() < Duration::from_secs(20) => std::thread::sleep(Duration::from_millis(100)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("agy timed out".into());
            }
        }
    };
    let (stdout, stderr) = reader.join().map_err(|_| "agy failed".to_string())?;
    if !status.success() && stdout.trim().is_empty() {
        let e = stderr.to_lowercase();
        return Err(if e.contains("not recognized") || e.contains("not found") { "agy not found" } else { "agy: sign in first" }.into());
    }
    Ok(stdout)
}

fn fetch_antigravity() -> LimitState {
    match run_agy() {
        Ok(out) => parse_agy(&out),
        Err(e) if e == "agy: sign in first" => LimitState::NoLogin,
        Err(e) => LimitState::Error(e),
    }
}

/// Lower-cased key with `_` and `-` removed, so `remainingFraction` == `remaining_fraction`.
fn norm(k: &str) -> String {
    k.chars().filter(|c| *c != '_' && *c != '-').flat_map(|c| c.to_lowercase()).collect()
}

fn get_norm<'a>(o: &'a serde_json::Value, names: &[&str]) -> Option<&'a serde_json::Value> {
    o.as_object()?.iter().find(|(k, _)| names.contains(&norm(k).as_str())).map(|(_, v)| v)
}

/// First value stored under `name` anywhere in the document.
fn find_key<'a>(v: &'a serde_json::Value, name: &str) -> Option<&'a serde_json::Value> {
    match v {
        serde_json::Value::Object(m) => {
            if let Some((_, x)) = m.iter().find(|(k, _)| norm(k) == name) {
                return Some(x);
            }
            m.values().find_map(|x| find_key(x, name))
        }
        serde_json::Value::Array(a) => a.iter().find_map(|x| find_key(x, name)),
        _ => None,
    }
}

/// `agy usage --json`: groups -> buckets, each with a cadence (5-hour / weekly), the fraction
/// still remaining and a reset time. The most constrained bucket of each cadence is shown.
fn parse_agy(out: &str) -> LimitState {
    // Tolerate a banner before the JSON.
    let Some(start) = out.find(|c| c == '{' || c == '[') else { return LimitState::Error("no usage data".into()) };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&out[start..]) else { return LimitState::Error("unreadable output".into()) };
    let Some(groups) = find_key(&v, "groups").and_then(|g| g.as_array()) else { return LimitState::Error("unknown format".into()) };

    let (mut five_hour, mut week): (Option<Window>, Option<Window>) = (None, None);
    let consider = |slot: &mut Option<Window>, win: Window| {
        if slot.map_or(true, |s| win.pct > s.pct) {
            *slot = Some(win);
        }
    };
    for g in groups {
        let Some(buckets) = get_norm(g, &["buckets", "limits", "quotas"]).and_then(|b| b.as_array()) else { continue };
        for b in buckets {
            if get_norm(b, &["disabled"]).and_then(|d| d.as_bool()) == Some(true) {
                continue;
            }
            let frac = get_norm(b, &["remainingfraction"]).and_then(|x| x.as_f64()).or_else(|| {
                get_norm(b, &["remainingpercent", "percentremaining"]).and_then(|x| x.as_f64()).map(|p| p / 100.0)
            });
            let Some(frac) = frac else { continue };
            let reset = get_norm(b, &["resettime", "resetsat", "resetat", "reset"]).and_then(|r| match r {
                serde_json::Value::String(t) => parse_iso(t),
                serde_json::Value::Number(n) => n.as_u64().map(|x| if x > 1_000_000_000_000 { x / 1000 } else { x }),
                _ => None,
            });
            let text = ["window", "bucketid", "displayname", "name", "id"]
                .iter()
                .filter_map(|k| get_norm(b, &[k]).and_then(|x| x.as_str()))
                .collect::<Vec<_>>()
                .join(" ")
                .to_lowercase();
            let win = Window { pct: (100.0 - frac * 100.0).clamp(0.0, 100.0) as f32, resets_at: reset.unwrap_or(0) };
            if ["session", "5h", "5-hour", "5 hour", "five"].iter().any(|k| text.contains(k)) {
                consider(&mut five_hour, win);
            } else if text.contains("week") {
                consider(&mut week, win);
            }
        }
    }
    if five_hour.is_none() && week.is_none() {
        return LimitState::Error("no usage data".into());
    }
    LimitState::Ok { five_hour, week }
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
fn http_get(host: &str, path: &str, headers: &str) -> Result<(u32, String), String> {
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
            Handle(WinHttpOpen(w!("HalfMac/0.4"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0)),
            "open",
        )?;
        let _ = WinHttpSetTimeouts(session.0, 5000, 5000, 5000, 8000);
        let host_w: Vec<u16> = host.encode_utf16().chain(std::iter::once(0)).collect();
        let path_w: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let conn = ok(Handle(WinHttpConnect(session.0, PCWSTR(host_w.as_ptr()), 443, 0)), "connect")?;
        let req = ok(
            Handle(WinHttpOpenRequest(
                conn.0,
                w!("GET"),
                PCWSTR(path_w.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                WINHTTP_FLAG_SECURE,
            )),
            "request",
        )?;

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
