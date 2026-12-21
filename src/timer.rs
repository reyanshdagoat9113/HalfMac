//! Countdown timer: state + the timer page.
//! No thread: the island runs a 500 ms clock only while a timer is running.

use std::time::{Duration, Instant};

use crate::ui::{arc_path, pause_icon, play_icon, Ctx, Hit, ACCENT};

/// (x dp, label, seconds). The last one ("+1m") adds time instead of starting a preset.
const CHIPS: [(f32, &str, u64); 5] = [(12.0, "2m", 120), (46.0, "5m", 300), (80.0, "10m", 600), (114.0, "20m", 1200), (148.0, "+1m", 60)];
const CHIP_W: f32 = 32.0;
const CHIP_Y: f32 = 58.0;
const CHIP_H: f32 = 19.0;
const PLAY: (f32, f32) = (212.0, 38.0);
const RESET: (f32, f32) = (246.0, 38.0);

pub struct Timer {
    remaining: Duration,
    total: Duration,
    since: Option<Instant>,
    pub done: bool,
}

impl Timer {
    pub const fn new() -> Self {
        Self { remaining: Duration::ZERO, total: Duration::ZERO, since: None, done: false }
    }

    pub fn remaining(&self) -> Duration {
        match self.since {
            Some(t0) => self.remaining.saturating_sub(t0.elapsed()),
            None => self.remaining,
        }
    }

    pub fn running(&self) -> bool {
        self.since.is_some()
    }

    /// Worth showing on the collapsed island?
    pub fn active(&self) -> bool {
        self.running() || self.done || !self.remaining.is_zero()
    }

    pub fn label(&self) -> String {
        let secs = self.remaining().as_secs_f32().ceil() as u64;
        if secs >= 3600 {
            format!("{}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
        } else {
            format!("{:02}:{:02}", secs / 60, secs % 60)
        }
    }

    /// Fraction of the timer still left (1.0 = just started).
    fn fraction(&self) -> f32 {
        if self.total.is_zero() {
            0.0
        } else {
            (self.remaining().as_secs_f32() / self.total.as_secs_f32()).clamp(0.0, 1.0)
        }
    }

    fn start(&mut self, secs: u64) {
        self.total = Duration::from_secs(secs);
        self.remaining = self.total;
        self.since = Some(Instant::now());
        self.done = false;
    }

    fn add(&mut self, secs: u64) {
        let r = self.remaining() + Duration::from_secs(secs);
        self.remaining = r;
        self.total += Duration::from_secs(secs);
        if self.running() {
            self.since = Some(Instant::now());
        }
        self.done = false;
    }

    fn toggle(&mut self) {
        if self.running() {
            self.remaining = self.remaining();
            self.since = None;
        } else if !self.remaining.is_zero() {
            self.since = Some(Instant::now());
            self.done = false;
        }
    }

    fn reset(&mut self) {
        *self = Self::new();
    }

    /// Call from the clock. Returns true exactly once, when the timer reaches zero.
    pub fn tick(&mut self) -> bool {
        if self.running() && self.remaining().is_zero() {
            self.remaining = Duration::ZERO;
            self.since = None;
            self.done = true;
            return true;
        }
        false
    }

    pub fn click(&mut self, hit: Hit) {
        match hit {
            Hit::Chip(i) if i < 4 => self.start(CHIPS[i].2),
            Hit::Chip(i) => self.add(CHIPS[i].2),
            Hit::TimerPlay => self.toggle(),
            Hit::TimerReset => self.reset(),
            _ => {}
        }
    }
}

pub fn hit(lx: f32, ly: f32) -> Option<Hit> {
    for (i, (x, _, _)) in CHIPS.iter().enumerate() {
        if lx >= *x && lx <= x + CHIP_W && ly >= CHIP_Y - 2.0 && ly <= CHIP_Y + CHIP_H + 2.0 {
            return Some(Hit::Chip(i));
        }
    }
    let d = |c: (f32, f32)| ((lx - c.0).powi(2) + (ly - c.1).powi(2)).sqrt();
    if d(PLAY) <= 20.0 {
        return Some(Hit::TimerPlay);
    }
    if d(RESET) <= 14.0 {
        return Some(Hit::TimerReset);
    }
    None
}

pub fn draw(c: &mut Ctx, t: &Timer, hover: Option<Hit>) {
    // Big time (or "Done").
    if c.fits(52.0) {
        c.set_style(true, true);
        if t.done {
            c.text("Done", 20.0, 46.0, 34.0, ACCENT, 1.0, 170.0);
        } else {
            let alpha = if t.active() { 1.0 } else { 0.4 };
            c.text(&t.label(), 20.0, 46.0, 34.0, [255, 255, 255], alpha, 170.0);
        }
        c.set_style(false, false);
    }

    // Preset chips.
    if c.fits(CHIP_Y + CHIP_H) {
        for (i, (x, label, _)) in CHIPS.iter().enumerate() {
            let bg = if hover == Some(Hit::Chip(i)) { 55 } else { 22 };
            c.rrect(*x, CHIP_Y, CHIP_W, CHIP_H, 9.5, [255, 255, 255, bg]);
            c.text_c(label, x + CHIP_W / 2.0, CHIP_Y + 13.5, 11.0, [235, 235, 240], 1.0);
        }
    }

    // Play/pause button with a progress ring.
    if c.fits(PLAY.1 + 20.0) {
        let (cx, cy) = c.pt(PLAY.0, PLAY.1);
        let s = c.s;
        if hover == Some(Hit::TimerPlay) {
            c.rrect(PLAY.0 - 19.0, PLAY.1 - 19.0, 38.0, 38.0, 19.0, [255, 255, 255, 30]);
        }
        if let Some(ring) = arc_path(cx, cy, 16.0 * s, 0.0, std::f32::consts::TAU) {
            c.stroke(&ring, 2.4, [255, 255, 255, 40], false);
        }
        let frac = t.fraction();
        if frac > 0.0 {
            if let Some(arc) = arc_path(cx, cy, 16.0 * s, -std::f32::consts::FRAC_PI_2, std::f32::consts::TAU * frac) {
                c.stroke(&arc, 2.4, [ACCENT[0], ACCENT[1], ACCENT[2], 255], false);
            }
        }
        let icon = if t.running() { pause_icon(cx, cy, s * 0.95) } else { play_icon(cx, cy, s * 0.95) };
        if let Some(p) = icon {
            c.fill(&p, [255, 255, 255, 255]);
        }

        // Reset (a small rounded square = stop).
        let a = if hover == Some(Hit::TimerReset) { 255 } else { 150 };
        c.rrect(RESET.0 - 5.0, RESET.1 - 5.0, 10.0, 10.0, 2.5, [200, 200, 205, a]);
    }
}
