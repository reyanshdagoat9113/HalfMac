//! "Glass" look shared by the island, the top bar and the quick-settings panel.
//!
//! Windows can't blur the area behind a per-pixel-alpha window, so we do it ourselves:
//! 1. grab the screen pixels behind the window (our own windows are excluded from capture),
//! 2. blur them (shrink, box blur, enlarge: a few thousand pixels, well under a millisecond),
//! 3. paint them inside the shape, then add a tint, a soft top highlight and a bright rim.
//!
//! The backdrop is refreshed only when something likely changed (window opened, app switched,
//! minute tick), never on a timer, so it costs nothing while idle.

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::null_mut;

use tiny_skia::{
    Color, FillRule, FilterQuality, GradientStop, LinearGradient, Paint, Path, Pixmap, PixmapPaint, Point,
    SpreadMode, Stroke, Transform,
};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::{SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE};

/// Keep this window out of screen captures, so grabbing "what's behind" never grabs ourselves.
pub fn exclude_from_capture(hwnd: HWND) {
    unsafe {
        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
    }
}

const SHRINK: usize = 4;

/// Blurred copy of the screen at (x, y, w, h) in physical pixels. `radius_dp` is the blur size.
pub fn backdrop(x: i32, y: i32, w: i32, h: i32, radius_dp: f32, scale: f32) -> Option<Pixmap> {
    if w < SHRINK as i32 * 2 || h < SHRINK as i32 * 2 {
        return None;
    }
    let (w, h) = (w as usize, h as usize);
    let mut rgba = vec![0u8; w * h * 4];
    unsafe {
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(screen);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = null_mut();
        let dib = CreateDIBSection(screen, &bmi, DIB_RGB_COLORS, &mut bits, None, 0);
        let ok = match dib {
            Ok(dib) if !bits.is_null() => {
                let old = SelectObject(mem, dib);
                let copied = BitBlt(mem, 0, 0, w as i32, h as i32, screen, x, y, SRCCOPY | CAPTUREBLT).is_ok();
                if copied {
                    let src = std::slice::from_raw_parts(bits as *const u8, w * h * 4);
                    for (d, s) in rgba.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                        d[0] = s[2];
                        d[1] = s[1];
                        d[2] = s[0];
                        d[3] = 255;
                    }
                }
                SelectObject(mem, old);
                let _ = DeleteObject(dib);
                copied
            }
            _ => false,
        };
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        if !ok {
            return None;
        }
    }

    // An all-black grab means the capture didn't work on this machine: don't paint it.
    if !rgba.chunks_exact(4).any(|p| p[0] > 2 || p[1] > 2 || p[2] > 2) {
        return None;
    }

    // Shrink by SHRINK (average blocks), blur small, enlarge smoothly.
    let (sw, sh) = (w / SHRINK, h / SHRINK);
    let mut small = vec![0u8; sw * sh * 4];
    for sy in 0..sh {
        for sx in 0..sw {
            let mut acc = [0u32; 3];
            for dy in 0..SHRINK {
                for dx in 0..SHRINK {
                    let i = ((sy * SHRINK + dy) * w + sx * SHRINK + dx) * 4;
                    acc[0] += rgba[i] as u32;
                    acc[1] += rgba[i + 1] as u32;
                    acc[2] += rgba[i + 2] as u32;
                }
            }
            let o = (sy * sw + sx) * 4;
            let n = (SHRINK * SHRINK) as u32;
            small[o] = (acc[0] / n) as u8;
            small[o + 1] = (acc[1] / n) as u8;
            small[o + 2] = (acc[2] / n) as u8;
            small[o + 3] = 255;
        }
    }
    let r = ((radius_dp * scale / SHRINK as f32).round() as usize).clamp(1, 24);
    for _ in 0..2 {
        box_blur(&mut small, sw, sh, r, true);
        box_blur(&mut small, sw, sh, r, false);
    }

    let small_pm = Pixmap::from_vec(small, tiny_skia::IntSize::from_wh(sw as u32, sh as u32)?)?;
    let mut out = Pixmap::new(w as u32, h as u32)?;
    let paint = PixmapPaint { quality: FilterQuality::Bilinear, ..Default::default() };
    out.draw_pixmap(0, 0, small_pm.as_ref(), &paint, Transform::from_scale(w as f32 / sw as f32, h as f32 / sh as f32), None);
    Some(out)
}

/// One pass of a box blur along rows (`horizontal`) or columns. Edges repeat.
fn box_blur(buf: &mut [u8], w: usize, h: usize, r: usize, horizontal: bool) {
    let (lines, len, step, line_step) = if horizontal { (h, w, 4, w * 4) } else { (w, h, w * 4, 4) };
    let mut tmp = vec![0u8; len * 4];
    let win = (2 * r + 1) as u32;
    for line in 0..lines {
        let base = line * line_step;
        let at = |i: isize| -> usize { base + (i.clamp(0, len as isize - 1) as usize) * step };
        for c in 0..3 {
            let mut sum: u32 = 0;
            for i in -(r as isize)..=(r as isize) {
                sum += buf[at(i) + c] as u32;
            }
            for i in 0..len {
                tmp[i * 4 + c] = (sum / win) as u8;
                sum += buf[at(i as isize + r as isize + 1) + c] as u32;
                sum -= buf[at(i as isize - r as isize) + c] as u32;
            }
        }
        for i in 0..len {
            let o = base + i * step;
            buf[o] = tmp[i * 4];
            buf[o + 1] = tmp[i * 4 + 1];
            buf[o + 2] = tmp[i * 4 + 2];
        }
    }
}

/// Paint a glass surface inside `path` (whose bounding box is `bounds` = x, y, w, h in canvas px).
/// - `backdrop`: blurred screen, same size and origin as the canvas (None = just the tint)
/// - `tint`: color laid over the blur (alpha controls how see-through it is)
/// - `highlight`: strength 0-255 of the soft light along the top
/// - `rim`: draw the bright glass edge (light at the top-left, fading, then a faint glint bottom-right)
pub fn fill_glass(
    pm: &mut Pixmap,
    path: &Path,
    bounds: (f32, f32, f32, f32),
    backdrop: Option<&Pixmap>,
    tint: [u8; 4],
    highlight: u8,
    rim: bool,
    scale: f32,
) {
    let (bx, by, bw, bh) = bounds;
    let id = Transform::identity();

    if let Some(bg) = backdrop {
        let mut p = Paint::default();
        p.anti_alias = true;
        p.shader = tiny_skia::Pattern::new(bg.as_ref(), SpreadMode::Pad, FilterQuality::Nearest, 1.0, id);
        pm.fill_path(path, &p, FillRule::Winding, id, None);
    }

    let mut p = Paint::default();
    p.anti_alias = true;
    p.set_color_rgba8(tint[0], tint[1], tint[2], tint[3]);
    pm.fill_path(path, &p, FillRule::Winding, id, None);

    if highlight > 0 {
        if let Some(sh) = LinearGradient::new(
            Point::from_xy(bx, by),
            Point::from_xy(bx, by + bh * 0.6),
            vec![
                GradientStop::new(0.0, Color::from_rgba8(255, 255, 255, highlight)),
                GradientStop::new(1.0, Color::from_rgba8(255, 255, 255, 0)),
            ],
            SpreadMode::Pad,
            id,
        ) {
            let mut hp = Paint::default();
            hp.anti_alias = true;
            hp.shader = sh;
            pm.fill_path(path, &hp, FillRule::Winding, id, None);
        }
    }

    if rim {
        if let Some(sh) = LinearGradient::new(
            Point::from_xy(bx, by),
            Point::from_xy(bx + bw, by + bh),
            vec![
                GradientStop::new(0.0, Color::from_rgba8(255, 255, 255, 190)),
                GradientStop::new(0.45, Color::from_rgba8(255, 255, 255, 38)),
                GradientStop::new(0.8, Color::from_rgba8(255, 255, 255, 30)),
                GradientStop::new(1.0, Color::from_rgba8(255, 255, 255, 110)),
            ],
            SpreadMode::Pad,
            id,
        ) {
            let mut rp = Paint::default();
            rp.anti_alias = true;
            rp.shader = sh;
            let stroke = Stroke { width: (1.2 * scale).max(1.0), ..Default::default() };
            pm.stroke_path(path, &rp, &stroke, id, None);
        }
    }
}

thread_local! {
    static NOISE: Pixmap = make_noise();
}

/// A 128 px tile of fine white and black grain, each speck with a random strength.
fn make_noise() -> Pixmap {
    let mut pm = Pixmap::new(128, 128).expect("noise tile");
    let mut seed: u32 = 0x9E37_79B9;
    for px in pm.data_mut().chunks_exact_mut(4) {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let a = (seed >> 16) as u8;
        let v = if seed & 0x100 != 0 { a } else { 0 }; // premultiplied: white = a, black = 0
        px.copy_from_slice(&[v, v, v, a]);
    }
    pm
}

/// Acrylic texture: a fine grain over the glass (`strength` ~0.04-0.09 is subtle).
pub fn noise(pm: &mut Pixmap, path: &Path, strength: f32) {
    NOISE.with(|n| {
        let mut p = Paint::default();
        p.anti_alias = true;
        p.shader = tiny_skia::Pattern::new(n.as_ref(), SpreadMode::Repeat, FilterQuality::Nearest, strength, Transform::identity());
        pm.fill_path(path, &p, FillRule::Winding, Transform::identity(), None);
    });
}
