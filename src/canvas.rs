//! A layered window's pixel buffer: draw into a tiny-skia Pixmap, then `present` it with
//! per-pixel alpha. Used by the top bar.

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::null_mut;

use tiny_skia::Pixmap;
use windows::core::Result;
use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, UpdateLayeredWindow, ULW_ALPHA};

pub struct Canvas {
    hwnd: HWND,
    pub w: i32,
    pub h: i32,
    mem_dc: HDC,
    dib: HBITMAP,
    bits: *mut c_void,
    /// Reused every frame.
    pm: Option<Pixmap>,
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteDC(self.mem_dc);
            let _ = DeleteObject(self.dib);
        }
    }
}

impl Canvas {
    pub fn new(hwnd: HWND, w: i32, h: i32) -> Result<Self> {
        unsafe {
            let screen = GetDC(None);
            let mem_dc = CreateCompatibleDC(screen);
            ReleaseDC(None, screen);
            let (dib, bits) = make_dib(mem_dc, w, h)?;
            SelectObject(mem_dc, dib);
            Ok(Self { hwnd, w, h, mem_dc, dib, bits, pm: None })
        }
    }

    /// Change the buffer size (screen resolution change).
    pub fn resize(&mut self, w: i32, h: i32) -> Result<()> {
        if (w, h) == (self.w, self.h) {
            return Ok(());
        }
        unsafe {
            let (dib, bits) = make_dib(self.mem_dc, w, h)?;
            SelectObject(self.mem_dc, dib);
            let _ = DeleteObject(self.dib);
            self.dib = dib;
            self.bits = bits;
        }
        self.w = w;
        self.h = h;
        self.pm = None;
        Ok(())
    }

    /// A cleared pixmap to draw into. Hand it back with `present`.
    pub fn take(&mut self) -> Option<Pixmap> {
        let mut pm = self.pm.take().or_else(|| Pixmap::new(self.w as u32, self.h as u32))?;
        pm.fill(tiny_skia::Color::TRANSPARENT);
        Some(pm)
    }

    pub fn present(&mut self, pm: Pixmap) {
        self.present_shifted(pm, 0);
    }

    /// Like `present`, but the picture is moved down by `dy` pixels (what falls off the
    /// bottom is cut). Used to slide the dock in and out.
    pub fn present_shifted(&mut self, pm: Pixmap, dy: i32) {
        // tiny-skia gives premultiplied RGBA; Windows wants premultiplied BGRA.
        let src = pm.data();
        unsafe {
            let dst = std::slice::from_raw_parts_mut(self.bits as *mut u8, src.len());
            let row = self.w as usize * 4;
            if dy == 0 {
                for (d, p) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                    d[0] = p[2];
                    d[1] = p[1];
                    d[2] = p[0];
                    d[3] = p[3];
                }
            } else {
                dst.fill(0);
                for y in 0..self.h {
                    let ty = y + dy;
                    if ty < 0 || ty >= self.h {
                        continue;
                    }
                    let (s0, d0) = (y as usize * row, ty as usize * row);
                    for (d, p) in dst[d0..d0 + row].chunks_exact_mut(4).zip(src[s0..s0 + row].chunks_exact(4)) {
                        d[0] = p[2];
                        d[1] = p[1];
                        d[2] = p[0];
                        d[3] = p[3];
                    }
                }
            }
            let mut rect = RECT::default();
            let _ = GetWindowRect(self.hwnd, &mut rect);
            let pos = POINT { x: rect.left, y: rect.top };
            let size = SIZE { cx: self.w, cy: self.h };
            let src_pt = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = UpdateLayeredWindow(
                self.hwnd,
                None,
                Some(&pos),
                Some(&size),
                self.mem_dc,
                Some(&src_pt),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
        }
        self.pm = Some(pm);
    }
}

unsafe fn make_dib(dc: HDC, w: i32, h: i32) -> Result<(HBITMAP, *mut c_void)> {
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut c_void = null_mut();
    let dib = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)?;
    Ok((dib, bits))
}
