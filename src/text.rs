//! Tiny text renderer: fontdue rasterizes glyphs, we blend them into a tiny-skia Pixmap.
//! Uses Segoe UI from the Windows fonts folder (read at runtime, not bundled).
//! Limitation: only what Segoe UI covers. Hindi/CJK titles need a fallback font later.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use fontdue::{Font, FontSettings, Metrics};
use tiny_skia::Pixmap;

pub struct TextRenderer {
    font: Font,
    cache: HashMap<(char, u32), (Metrics, Vec<u8>)>,
}

impl TextRenderer {
    pub fn load() -> Option<Self> {
        let windir = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into());
        let bytes = std::fs::read(format!(r"{windir}\Fonts\segoeui.ttf")).ok()?;
        let font = Font::from_bytes(bytes, FontSettings::default()).ok()?;
        Some(Self { font, cache: HashMap::new() })
    }

    fn glyph(&mut self, ch: char, px: f32) -> &(Metrics, Vec<u8>) {
        self.cache
            .entry((ch, px.to_bits()))
            .or_insert_with(|| self.font.rasterize(ch, px))
    }

    pub fn width(&mut self, text: &str, px: f32) -> f32 {
        text.chars().map(|c| self.advance(c, px)).sum()
    }

    fn advance(&mut self, ch: char, px: f32) -> f32 {
        self.glyph(ch, px).0.advance_width
    }

    /// Draw `text` with its baseline at `baseline`, starting at `x`.
    /// Text longer than `max_w` is cut with an ellipsis. `alpha` is 0..1.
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
    ) {
        if alpha <= 0.0 || max_w <= 0.0 {
            return;
        }

        let chars: Vec<char> = text.chars().collect();
        let full: f32 = chars.iter().map(|&c| self.advance(c, px)).sum();
        let shown: Vec<char> = if full <= max_w {
            chars
        } else {
            let ell = self.advance('…', px);
            let mut out = Vec::new();
            let mut w = 0.0;
            for c in chars {
                let a = self.advance(c, px);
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
            let (m, bitmap) = self.glyph(c, px);
            let gx = (pen + m.xmin as f32).round() as i32;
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
            pen += m.advance_width;
        }
    }
}

thread_local! {
    static SHARED: RefCell<Option<Rc<RefCell<TextRenderer>>>> = const { RefCell::new(None) };
}

/// One font (about 1 MB) shared by every window instead of one copy each.
pub fn shared() -> Option<Rc<RefCell<TextRenderer>>> {
    SHARED.with(|s| {
        let mut s = s.borrow_mut();
        if s.is_none() {
            *s = TextRenderer::load().map(|t| Rc::new(RefCell::new(t)));
        }
        s.clone()
    })
}
