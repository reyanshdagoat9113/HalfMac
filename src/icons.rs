//! Small vector icons shared by the top bar and the quick-settings panel.
//! Every icon is drawn centered at (cx, cy) in dp, ~14 dp tall, through a `col` function
//! so the bar can reuse the same code for its dark shadow pass.

use tiny_skia::PathBuilder;

use crate::ui::{arc_path, Ctx};

pub type Col<'a> = &'a dyn Fn([u8; 4]) -> [u8; 4];

/// Speaker with 0-3 sound waves; a slash when muted.
pub fn speaker(c: &mut Ctx, cx: f32, cy: f32, level: f32, muted: bool, col: Col) {
    let s = c.s;
    let (px, py) = c.pt(cx - 7.0, cy);
    let mut pb = PathBuilder::new();
    pb.move_to(px, py - 2.6 * s);
    pb.line_to(px + 2.6 * s, py - 2.6 * s);
    pb.line_to(px + 6.4 * s, py - 6.0 * s);
    pb.line_to(px + 6.4 * s, py + 6.0 * s);
    pb.line_to(px + 2.6 * s, py + 2.6 * s);
    pb.line_to(px, py + 2.6 * s);
    pb.close();
    if let Some(p) = pb.finish() {
        c.fill(&p, col([255, 255, 255, 240]));
    }
    let waves = if muted { 0 } else if level <= 0.0 { 0 } else if level < 0.34 { 1 } else if level < 0.67 { 2 } else { 3 };
    let (wx, wy) = c.pt(cx - 0.6, cy);
    let half = 0.95;
    for (i, r) in [3.4f32, 6.0, 8.6].iter().enumerate() {
        if i < waves {
            if let Some(p) = arc_path(wx, wy, r * s, -half, half * 2.0) {
                c.stroke(&p, 1.4, col([255, 255, 255, 230]), false);
            }
        }
    }
    if muted {
        let (ax, ay) = c.pt(cx + 2.0, cy - 3.6);
        let mut pb = PathBuilder::new();
        pb.move_to(ax, ay);
        pb.line_to(ax + 6.0 * s, ay + 7.2 * s);
        if let Some(p) = pb.finish() {
            c.stroke(&p, 1.5, col([255, 255, 255, 230]), false);
        }
        let mut pb = PathBuilder::new();
        pb.move_to(ax + 6.0 * s, ay);
        pb.line_to(ax, ay + 7.2 * s);
        if let Some(p) = pb.finish() {
            c.stroke(&p, 1.5, col([255, 255, 255, 230]), false);
        }
    }
}

/// Sun: a disc with eight rays.
pub fn sun(c: &mut Ctx, cx: f32, cy: f32, col: Col) {
    c.rrect(cx - 2.8, cy - 2.8, 5.6, 5.6, 2.8, col([255, 255, 255, 240]));
    let s = c.s;
    let (px, py) = c.pt(cx, cy);
    for i in 0..8 {
        let a = i as f32 * std::f32::consts::FRAC_PI_4;
        let (sn, cs) = a.sin_cos();
        let mut pb = PathBuilder::new();
        pb.move_to(px + cs * 4.9 * s, py + sn * 4.9 * s);
        pb.line_to(px + cs * 6.8 * s, py + sn * 6.8 * s);
        if let Some(p) = pb.finish() {
            c.stroke(&p, 1.3, col([255, 255, 255, 230]), false);
        }
    }
}

/// The Bluetooth rune. Dimmed when `on` is false.
pub fn bluetooth(c: &mut Ctx, cx: f32, cy: f32, on: bool, col: Col) {
    let s = c.s;
    let (px, py) = c.pt(cx, cy);
    let u = s * 1.0;
    let mut pb = PathBuilder::new();
    pb.move_to(px - 4.2 * u, py - 3.6 * u);
    pb.line_to(px + 4.0 * u, py + 3.6 * u);
    pb.line_to(px, py + 7.0 * u);
    pb.line_to(px, py - 7.0 * u);
    pb.line_to(px + 4.0 * u, py - 3.6 * u);
    pb.line_to(px - 4.2 * u, py + 3.6 * u);
    if let Some(p) = pb.finish() {
        c.stroke(&p, 1.4, col([255, 255, 255, if on { 240 } else { 110 }]), false);
    }
}


// ------------------------------------------------------------ top bar window buttons

/// Outline of a rounded rectangle, all in dp.
fn frame(c: &mut Ctx, x: f32, y: f32, w: f32, h: f32, r: f32, width: f32, rgba: [u8; 4]) {
    let s = c.s;
    let (px, py) = c.pt(x, y);
    if let Some(p) = crate::draw::rounded_rect(px, py, w * s, h * s, r * s) {
        c.stroke(&p, width, rgba, false);
    }
}

fn seg(c: &mut Ctx, a: (f32, f32), b: (f32, f32), width: f32, rgba: [u8; 4]) {
    let (x0, y0) = c.pt(a.0, a.1);
    let (x1, y1) = c.pt(b.0, b.1);
    let mut pb = PathBuilder::new();
    pb.move_to(x0, y0);
    pb.line_to(x1, y1);
    if let Some(p) = pb.finish() {
        c.stroke(&p, width, rgba, false);
    }
}

/// Task view (Win+Tab): a big window with a smaller one peeking out on each side.
pub fn task_view(c: &mut Ctx, cx: f32, cy: f32, col: Col) {
    let k = col([255, 255, 255, 235]);
    frame(c, cx - 4.2, cy - 4.4, 8.4, 8.8, 1.8, 1.3, k);
    seg(c, (cx - 7.0, cy - 2.2), (cx - 7.0, cy + 2.2), 1.3, k);
    seg(c, (cx + 7.0, cy - 2.2), (cx + 7.0, cy + 2.2), 1.3, k);
}

/// Switch window (Alt+Tab): two windows, one in front of the other.
pub fn switch_window(c: &mut Ctx, cx: f32, cy: f32, col: Col) {
    let k = col([255, 255, 255, 235]);
    seg(c, (cx - 2.0, cy - 6.0), (cx + 5.6, cy - 6.0), 1.3, k);
    seg(c, (cx + 5.6, cy - 6.0), (cx + 5.6, cy + 1.4), 1.3, k);
    frame(c, cx - 6.2, cy - 3.4, 9.6, 9.2, 1.8, 1.3, k);
}

/// Switch desktop: two arrows, right then left.
pub fn switch_desktop(c: &mut Ctx, cx: f32, cy: f32, col: Col) {
    let k = col([255, 255, 255, 235]);
    seg(c, (cx - 6.5, cy - 2.6), (cx + 6.0, cy - 2.6), 1.3, k);
    seg(c, (cx + 3.2, cy - 5.2), (cx + 6.0, cy - 2.6), 1.3, k);
    seg(c, (cx + 3.2, cy), (cx + 6.0, cy - 2.6), 1.3, k);
    seg(c, (cx + 6.5, cy + 2.6), (cx - 6.0, cy + 2.6), 1.3, k);
    seg(c, (cx - 3.2, cy), (cx - 6.0, cy + 2.6), 1.3, k);
    seg(c, (cx - 3.2, cy + 5.2), (cx - 6.0, cy + 2.6), 1.3, k);
}

/// New desktop: a screen with a plus in it.
pub fn new_desktop(c: &mut Ctx, cx: f32, cy: f32, col: Col) {
    let k = col([255, 255, 255, 235]);
    frame(c, cx - 7.0, cy - 5.4, 14.0, 10.8, 2.4, 1.3, k);
    seg(c, (cx - 2.6, cy), (cx + 2.6, cy), 1.3, k);
    seg(c, (cx, cy - 2.6), (cx, cy + 2.6), 1.3, k);
}
