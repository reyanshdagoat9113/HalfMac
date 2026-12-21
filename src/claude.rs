//! Claude page: a launch button plus Claude Code usage read from its local log files.
//!
//! Usage is counted from `~/.claude/projects/**/*.jsonl` (input + output + cache-write
//! tokens per message). There is no exact plan limit available locally, so the bar compares
//! the current 5-hour block with your biggest block in the last 30 days.
//!
//! Cost: a background thread wakes once a minute, reads only the bytes appended to log
//! files since last time, and keeps per-minute token sums (a few KB of RAM).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, SW_SHOWNORMAL, WM_APP};

use crate::ui::{spark_icon, Ctx, Hit, ACCENT};

pub const WM_USAGE: u32 = WM_APP + 2;

const BLOCK_SECS: u64 = 5 * 3600;
const HISTORY_SECS: u64 = 30 * 86400;
const WEEK_SECS: u64 = 7 * 86400;
const BTN: (f32, f32, f32) = (12.0, 12.0, 40.0); // x, y, size (dp)

#[derive(Clone, Default, PartialEq)]
pub struct Usage {
    /// Any usage found at all?
    pub found: bool,
    /// Tokens in the current 5-hour block (0 if none is active).
    pub block_tokens: u64,
    /// Seconds until the current block ends, if one is active.
    pub block_left: Option<u64>,
    /// Biggest block in the history window (for the bar).
    pub max_block: u64,
    pub week_tokens: u64,
}

static LATEST: Mutex<Usage> =
    Mutex::new(Usage { found: false, block_tokens: 0, block_left: None, max_block: 0, week_tokens: 0 });

pub fn latest() -> Usage {
    LATEST.lock().map(|g| g.clone()).unwrap_or_default()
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

fn fmt_tokens(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=999_999 => format!("{}k", n / 1000),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

fn fmt_left(secs: u64) -> String {
    let (h, m) = (secs / 3600, secs / 60 % 60);
    if h > 0 { format!("{h}h {m}m") } else { format!("{m}m") }
}

pub fn draw(c: &mut Ctx, u: &Usage, hover: Option<Hit>) {
    // Launch button.
    if c.fits(52.0) {
        let lift = if hover == Some(Hit::Claude) { 30 } else { 0 };
        c.rrect(BTN.0, BTN.1, BTN.2, BTN.2, 10.0, [58 + lift, 40 + lift / 2, 34 + lift / 2, 255]);
        let (cx, cy) = c.pt(BTN.0 + BTN.2 / 2.0, BTN.1 + BTN.2 / 2.0);
        if let Some(p) = spark_icon(cx, cy, 3.5 * c.s, 11.0 * c.s) {
            c.stroke(&p, 2.4, [ACCENT[0], ACCENT[1], ACCENT[2], 255], false);
        }
    }

    let (title, sub) = if !u.found {
        ("No Claude Code usage".to_string(), "Run Claude Code to see it here".to_string())
    } else if let Some(left) = u.block_left {
        (
            format!("{} tokens · 5h block", fmt_tokens(u.block_tokens)),
            format!("resets in {} · week {}", fmt_left(left), fmt_tokens(u.week_tokens)),
        )
    } else {
        ("No active 5h block".to_string(), format!("week {}", fmt_tokens(u.week_tokens)))
    };
    if c.fits(28.0) {
        c.text(&title, 60.0, 24.0, 13.0, [255, 255, 255], 1.0, 166.0);
    }
    if c.fits(42.0) {
        c.text(&sub, 60.0, 38.0, 11.0, [160, 160, 165], 1.0, 166.0);
    }

    // Bar: current block vs your biggest block.
    if c.fits(52.0) {
        c.rrect(60.0, 46.0, 166.0, 4.0, 2.0, [255, 255, 255, 30]);
        if u.found && u.max_block > 0 && u.block_left.is_some() {
            let f = (u.block_tokens as f32 / u.max_block as f32).clamp(0.02, 1.0);
            c.rrect(60.0, 46.0, 166.0 * f, 4.0, 2.0, [ACCENT[0], ACCENT[1], ACCENT[2], 255]);
        }
    }
}

// ------------------------------------------------------------------ scanning

pub fn start(hwnd: isize) {
    std::thread::spawn(move || {
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
        }
        let mut scanner = Scanner::new();
        let mut last = Usage::default();
        loop {
            scanner.scan();
            let u = scanner.summary(now());
            if u != last {
                if let Ok(mut g) = LATEST.lock() {
                    *g = u.clone();
                }
                last = u;
                unsafe {
                    let _ = PostMessageW(HWND(hwnd as *mut _), WM_USAGE, WPARAM(0), LPARAM(0));
                }
            }
            std::thread::sleep(Duration::from_secs(60));
        }
    });
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

struct Scanner {
    root: Option<PathBuf>,
    /// Bytes already consumed per file.
    offsets: HashMap<PathBuf, u64>,
    /// Tokens per minute (epoch minutes).
    minutes: BTreeMap<u64, u64>,
    seen: HashSet<u64>,
}

impl Scanner {
    fn new() -> Self {
        let base = std::env::var_os("CLAUDE_CONFIG_DIR")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join(".claude")));
        Self {
            root: base.map(|b| b.join("projects")),
            offsets: HashMap::new(),
            minutes: BTreeMap::new(),
            seen: HashSet::new(),
        }
    }

    fn scan(&mut self) {
        let Some(root) = self.root.clone() else { return };
        let mut files = Vec::new();
        collect_jsonl(&root, &mut files, 0);
        let cutoff = SystemTime::now() - Duration::from_secs(HISTORY_SECS);
        for path in files {
            let Ok(meta) = std::fs::metadata(&path) else { continue };
            if meta.modified().map_or(true, |m| m < cutoff) {
                continue;
            }
            let done = self.offsets.get(&path).copied().unwrap_or(0);
            if meta.len() < done {
                // File was replaced; start over for it.
                self.offsets.insert(path.clone(), 0);
            }
            let done = self.offsets.get(&path).copied().unwrap_or(0);
            if meta.len() == done {
                continue;
            }
            self.read_new(&path, done);
        }
        // Forget old minutes so memory stays flat.
        let limit = now().saturating_sub(HISTORY_SECS) / 60;
        self.minutes = self.minutes.split_off(&limit);
        if self.seen.len() > 20_000 {
            self.seen.clear();
        }
    }

    fn read_new(&mut self, path: &Path, from: u64) {
        let Ok(mut f) = File::open(path) else { return };
        if f.seek(SeekFrom::Start(from)).is_err() {
            return;
        }
        let mut reader = BufReader::new(f);
        let mut pos = from;
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if !line.ends_with('\n') {
                        break; // half-written line, pick it up next time
                    }
                    pos += n as u64;
                    self.take_line(&line);
                }
            }
        }
        self.offsets.insert(path.to_path_buf(), pos);
    }

    fn take_line(&mut self, line: &str) {
        if !line.contains("\"usage\"") {
            return;
        }
        let Some(ts) = str_after(line, "\"timestamp\":\"").and_then(parse_iso) else { return };
        let tokens = num_after(line, "\"input_tokens\":")
            + num_after(line, "\"output_tokens\":")
            + num_after(line, "\"cache_creation_input_tokens\":");
        if tokens == 0 {
            return;
        }
        // Streaming writes the same message several times; count it once.
        let mut h = DefaultHasher::new();
        str_after(line, "\"id\":\"msg_").hash(&mut h);
        str_after(line, "\"requestId\":\"").hash(&mut h);
        if !self.seen.insert(h.finish()) {
            return;
        }
        *self.minutes.entry(ts / 60).or_insert(0) += tokens;
    }

    /// Group into 5-hour blocks (same idea as ccusage) and summarise.
    fn summary(&self, now: u64) -> Usage {
        let mut u = Usage { found: !self.minutes.is_empty(), ..Default::default() };
        let mut block_start = 0u64;
        let mut last_ts = 0u64;
        let mut block_tokens = 0u64;
        let mut blocks: Vec<(u64, u64)> = Vec::new(); // (start, tokens)
        for (&min, &tokens) in &self.minutes {
            let ts = min * 60;
            if blocks.is_empty() || ts >= block_start + BLOCK_SECS || ts - last_ts >= BLOCK_SECS {
                if !blocks.is_empty() {
                    blocks.last_mut().unwrap().1 = block_tokens;
                }
                block_start = ts / 3600 * 3600;
                block_tokens = 0;
                blocks.push((block_start, 0));
            }
            block_tokens += tokens;
            last_ts = ts;
            if ts + WEEK_SECS >= now {
                u.week_tokens += tokens;
            }
        }
        if let Some(b) = blocks.last_mut() {
            b.1 = block_tokens;
        }
        u.max_block = blocks.iter().map(|b| b.1).max().unwrap_or(0);
        if let Some(&(start, tokens)) = blocks.last() {
            if now < start + BLOCK_SECS {
                u.block_tokens = tokens;
                u.block_left = Some(start + BLOCK_SECS - now);
            }
        }
        u
    }
}

fn collect_jsonl(dir: &Path, out: &mut Vec<PathBuf>, depth: u32) {
    if depth > 4 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            collect_jsonl(&p, out, depth + 1);
        } else if p.extension().is_some_and(|x| x == "jsonl") {
            out.push(p);
        }
    }
}

/// The text right after `key`, up to the next quote.
fn str_after<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let i = line.find(key)? + key.len();
    let rest = &line[i..];
    Some(&rest[..rest.find('"')?])
}

/// The number right after `key` (0 if missing).
fn num_after(line: &str, key: &str) -> u64 {
    let Some(i) = line.find(key) else { return 0 };
    line[i + key.len()..].bytes().take_while(u8::is_ascii_digit).fold(0u64, |n, d| n * 10 + (d - b'0') as u64)
}

/// "2026-12-21T17:46:03.123Z" -> epoch seconds (UTC).
fn parse_iso(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, m, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
    let (hh, mm, ss) = (n(11..13)?, n(14..16)?, n(17..19)?);
    // Days since 1970-01-01 (Howard Hinnant's civil-from-days, inverted).
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    u64::try_from(days * 86400 + hh * 3600 + mm * 60 + ss).ok()
}
