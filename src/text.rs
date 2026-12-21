//! Tiny text renderer: fontdue rasterizes glyphs, we blend them into a tiny-skia Pixmap.
//!
//! All text in the project uses Inter (SIL Open Font License, see `assets/Inter-LICENSE.txt`).
//! Regular and SemiBold are trimmed to Latin letters, digits and common punctuation and
//! embedded in the exe (about 26 KB each), so there is nothing to install and almost no RAM use.
//! Titles in other scripts (Hindi, Japanese, ...) are not supported.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use fontdue::{Font, FontSettings, Metrics};
use tiny_skia::Pixmap;

static REGULAR_TTF: &[u8] = include_bytes!("../assets/Inter-Regular.ttf");
static SEMIBOLD_TTF: &[u8] = include_bytes!("../assets/Inter-SemiBold.ttf");

#[derive(Clone, Copy, Default, PartialEq)]
pub struct Style {
    /// Inter SemiBold instead of Regular.
    pub bold: bool,
    /// Every digit takes the same width, so a ticking time doesn't wobble.
    pub tabular: bool,
}

pub struct TextRenderer {
    regular: Font,
    semibold: Font,
    cache: HashMap<(char, u32, bool), (Metrics, Vec<u8>)>,
}

impl TextRenderer {
    pub fn load() -> Option<Self> {
        let regular = Font::from_bytes(REGULAR_TTF, FontSettings::default()).ok()?;
        let semibold = Font::from_bytes(SEMIBOLD_TTF, FontSettings::default()).ok()?;
        Some(Self { regular, semibold, cache: HashMap::new() })
    }

    fn glyph(&mut self, ch: char, px: f32, bold: bool) -> &(Metrics, Vec<u8>) {
        let font = if bold { &self.semibold } else { &self.regular };
        self.cache.entry((ch, px.to_bits(), bold)).or_insert_with(|| font.rasterize(ch, px))
    }

    /// How far the pen moves after `ch`.
    fn advance(&mut self, ch: char, px: f32, st: Style) -> f32 {
        let cell = if st.tabular && ch.is_ascii_digit() { '0' } else { ch };
        self.glyph(cell, px, st.bold).0.advance_width
    }

    pub fn width(&mut self, text: &str, px: f32, st: Style) -> f32 {
        text.chars().map(|c| self.advance(c, px, st)).sum()
    }

    /// Draw `text` with its baseline at `baseline`, starting at `x`.
    /// Text longer than `max_w` is cut with an ellipsis. `alpha` is 0..1.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        pm: &mut Pixmap,
        text: &str,
        x: f32,
        baseline: f32,
        px: f32,
        rgb: [u8; 3],
        alpha: f32,
        max_w: f32,
        st: Style,
    ) {
        if alpha <= 0.0 || max_w <= 0.0 {
            return;
        }

        let chars: Vec<char> = text.chars().collect();
        let full: f32 = chars.iter().map(|&c| self.advance(c, px, st)).sum();
        let shown: Vec<char> = if full <= max_w {
            chars
        } else {
            let ell = self.advance('…', px, st);
            let mut out = Vec::new();
            let mut w = 0.0;
            for c in chars {
                let a = self.advance(c, px, st);
                if w + a + ell > max_w {
                    break;
                }
                w += a;
                out.push(c);
            }
            out.push('…');
            out
        };

        let (pw, ph) = (pm.width() as i32, pm.height() as i32);
        let data = pm.data_mut();
        let mut pen = x;
        for c in shown {
            let step = self.advance(c, px, st);
            let (m, bitmap) = self.glyph(c, px, st.bold);
            // In tabular mode a narrow digit (like 1) is centered in its cell.
            let center = if st.tabular && c.is_ascii_digit() { (step - m.advance_width) / 2.0 } else { 0.0 };
            let gx = (pen + center + m.xmin as f32).round() as i32;
            let gy = baseline.round() as i32 - m.height as i32 - m.ymin;
            for row in 0..m.height {
                let py = gy + row as i32;
                if py < 0 || py >= ph {
                    continue;
                }
                for col in 0..m.width {
                    let cx = gx + col as i32;
                    if cx < 0 || cx >= pw {
                        continue;
                    }
                    let a = bitmap[row * m.width + col] as f32 / 255.0 * alpha;
                    if a <= 0.0 {
                        continue;
                    }
                    // Premultiplied "over": out = src*a + dst*(1-a)
                    let i = ((py * pw + cx) * 4) as usize;
                    for k in 0..3 {
                        let s = rgb[k] as f32 * a;
                        data[i + k] = (s + data[i + k] as f32 * (1.0 - a)).min(255.0) as u8;
                    }
                    data[i + 3] = (a * 255.0 + data[i + 3] as f32 * (1.0 - a)).min(255.0) as u8;
                }
            }
            pen += step;
        }
    }
}

thread_local! {
    static SHARED: RefCell<Option<Rc<RefCell<TextRenderer>>>> = const { RefCell::new(None) };
}

/// One renderer shared by every window.
pub fn shared() -> Option<Rc<RefCell<TextRenderer>>> {
    SHARED.with(|s| {
        let mut s = s.borrow_mut();
        if s.is_none() {
            *s = TextRenderer::load().map(|t| Rc::new(RefCell::new(t)));
        }
        s.clone()
    })
}
