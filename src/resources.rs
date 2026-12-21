//! Resource page: CPU and memory usage, as a live graph plus a percentage.
//! Sampled once a second, and only while this page is open on the expanded island.

use std::collections::VecDeque;
use std::mem::size_of;

use tiny_skia::PathBuilder;
use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::GetSystemTimes;

use crate::ui::Ctx;

const N: usize = 40; // samples kept (about 40 seconds)
const CPU_COLOR: [u8; 3] = [100, 170, 255];
const MEM_COLOR: [u8; 3] = [52, 199, 89];

pub struct Resources {
    cpu: VecDeque<f32>,
    mem: VecDeque<f32>,
    prev: Option<(u64, u64)>, // (busy, total) ticks at the last sample
    mem_used_gb: f32,
    mem_total_gb: f32,
}

fn ticks(f: FILETIME) -> u64 {
    ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64
}

impl Resources {
    pub const fn new() -> Self {
        Self { cpu: VecDeque::new(), mem: VecDeque::new(), prev: None, mem_used_gb: 0.0, mem_total_gb: 0.0 }
    }

    /// Take a reading. The first call after `new`/`pause` only sets the baseline for CPU.
    pub fn sample(&mut self) {
        let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
        let ok = unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)).is_ok() };
        if ok {
            let total = ticks(kernel) + ticks(user); // kernel time already includes idle
            let busy = total.saturating_sub(ticks(idle));
            if let Some((pb, pt)) = self.prev {
                let dt = total.saturating_sub(pt);
                if dt > 0 {
                    push(&mut self.cpu, (busy.saturating_sub(pb) as f32 / dt as f32).clamp(0.0, 1.0));
                }
            }
            self.prev = Some((busy, total));
        }
        let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        if unsafe { GlobalMemoryStatusEx(&mut m).is_ok() } {
            const GB: f32 = 1024.0 * 1024.0 * 1024.0;
            self.mem_total_gb = m.ullTotalPhys as f32 / GB;
            self.mem_used_gb = (m.ullTotalPhys - m.ullAvailPhys) as f32 / GB;
            push(&mut self.mem, m.dwMemoryLoad as f32 / 100.0);
        }
    }

    /// Forget the CPU baseline (the page was closed for a while).
    pub fn pause(&mut self) {
        self.prev = None;
    }
}

fn push(q: &mut VecDeque<f32>, v: f32) {
    if q.len() == N {
        q.pop_front();
    }
    q.push_back(v);
}

pub fn draw(c: &mut Ctx, r: &Resources) {
    if !c.fits(76.0) {
        return;
    }
    let cols = [
        (18.0, "CPU", &r.cpu, CPU_COLOR, String::new()),
        (144.0, "Memory", &r.mem, MEM_COLOR, format!("{:.1} / {:.0} GB", r.mem_used_gb, r.mem_total_gb)),
    ];
    for (x, name, data, color, detail) in cols {
        let w = 112.0;
        c.set_style(false, false);
        c.text(name, x, 24.0, 11.5, [255, 255, 255], 0.65, 60.0);
        let pct = format!("{}%", (data.back().copied().unwrap_or(0.0) * 100.0).round() as i32);
        c.set_style(true, true);
        let pw = c.text_width(&pct, 15.0);
        c.text(&pct, x + w - pw, 25.0, 15.0, [255, 255, 255], 1.0, pw + 8.0);
        c.set_style(false, false);

        // Graph box.
        let (gy, gh) = (32.0, 38.0);
        c.rrect(x, gy, w, gh, 7.0, [255, 255, 255, 16]);
        if data.len() >= 2 {
            let s = c.s;
            let n = data.len();
            let pts: Vec<(f32, f32)> = data
                .iter()
                .enumerate()
                .map(|(i, v)| {
                    let fx = x + w - (n - 1 - i) as f32 * (w / (N - 1) as f32);
                    c.pt(fx, gy + gh - 2.0 - (gh - 4.0) * v)
                })
                .collect();
            let mut line = PathBuilder::new();
            line.move_to(pts[0].0, pts[0].1);
            for p in &pts[1..] {
                line.line_to(p.0, p.1);
            }
            let mut area = line.clone();
            let (bx, by) = c.pt(x + w, gy + gh - 1.0);
            area.line_to(bx, by);
            let (ax, ay) = c.pt(x + w - (n - 1) as f32 * (w / (N - 1) as f32), gy + gh - 1.0);
            area.line_to(ax, ay);
            area.close();
            if let Some(p) = area.finish() {
                c.fill(&p, [color[0], color[1], color[2], 60]);
            }
            if let Some(p) = line.finish() {
                c.stroke(&p, 1.5, [color[0], color[1], color[2], 255], false);
            }
            let _ = s;
        }
        if !detail.is_empty() {
            c.text(&detail, x, 83.0, 10.5, [255, 255, 255], 0.6, w);
        } else {
            c.text("Processor load", x, 83.0, 10.5, [255, 255, 255], 0.6, w);
        }
    }
}
