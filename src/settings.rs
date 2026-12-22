//! HalfMac's own settings (how the island behaves and looks), changed in the AI settings
//! pop-up. Plain atomics so any window can read them without locking; saved to
//! `%LOCALAPPDATA%\HalfMac\settings.txt` as `key=value` lines.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering::Relaxed};

/// Expand the island by clicking it instead of hovering.
pub static OPEN_ON_CLICK: AtomicBool = AtomicBool::new(false);
/// 0 snappy, 1 normal, 2 relaxed.
pub static SPEED: AtomicU8 = AtomicU8::new(1);
/// 0 small, 1 normal, 2 large.
pub static SIZE: AtomicU8 = AtomicU8::new(1);
/// 0 = the page you used last, 1..=4 = always open on that page (media, timer, resources, AI).
pub static START_PAGE: AtomicU8 = AtomicU8::new(0);
pub static SCROLL_PAGES: AtomicBool = AtomicBool::new(true);
pub static TIMER_BEEP: AtomicBool = AtomicBool::new(true);
pub static TIMER_POPUP: AtomicBool = AtomicBool::new(true);
pub static ALL_DISPLAYS: AtomicBool = AtomicBool::new(true);
/// Dock always visible (true) or sliding away until the mouse touches the bottom edge (false).
pub static DOCK_FIXED: AtomicBool = AtomicBool::new(false);

/// How much bigger or smaller than normal the island is drawn.
pub fn size_factor() -> f32 {
    match SIZE.load(Relaxed) {
        0 => 0.88,
        2 => 1.15,
        _ => 1.0,
    }
}

/// Spring (stiffness, damping) for the expand / collapse motion.
pub fn spring() -> (f32, f32) {
    match SPEED.load(Relaxed) {
        0 => (1700.0, 72.0),
        2 => (650.0, 46.0),
        _ => (1100.0, 58.0),
    }
}

fn file() -> Option<std::path::PathBuf> {
    Some(crate::dock::app_dir()?.join("settings.txt"))
}

pub fn load() {
    let text = file().and_then(|f| std::fs::read_to_string(f).ok()).unwrap_or_default();
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        let (k, v) = (k.trim(), v.trim());
        let b = v == "1";
        let n = v.parse::<u8>().unwrap_or(0);
        match k {
            "open_on_click" => OPEN_ON_CLICK.store(b, Relaxed),
            "speed" => SPEED.store(n.min(2), Relaxed),
            "size" => SIZE.store(n.min(2), Relaxed),
            "start_page" => START_PAGE.store(n.min(4), Relaxed),
            "scroll_pages" => SCROLL_PAGES.store(b, Relaxed),
            "timer_beep" => TIMER_BEEP.store(b, Relaxed),
            "timer_popup" => TIMER_POPUP.store(b, Relaxed),
            "all_displays" => ALL_DISPLAYS.store(b, Relaxed),
            "dock_fixed" => DOCK_FIXED.store(b, Relaxed),
            _ => {}
        }
    }
}

pub fn save() {
    let b = |a: &AtomicBool| a.load(Relaxed) as u8;
    let text = format!(
        "open_on_click={}\nspeed={}\nsize={}\nstart_page={}\nscroll_pages={}\ntimer_beep={}\ntimer_popup={}\nall_displays={}\ndock_fixed={}\n",
        b(&OPEN_ON_CLICK),
        SPEED.load(Relaxed),
        SIZE.load(Relaxed),
        START_PAGE.load(Relaxed),
        b(&SCROLL_PAGES),
        b(&TIMER_BEEP),
        b(&TIMER_POPUP),
        b(&ALL_DISPLAYS),
        b(&DOCK_FIXED),
    );
    if let Some(f) = file() {
        let _ = std::fs::write(f, text);
    }
}
