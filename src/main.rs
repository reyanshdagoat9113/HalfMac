// No console window in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod canvas;
mod claude;
mod controls;
mod dock;
mod draw;
mod glass;
mod icons;
mod island;
mod media;
mod spring;
mod text;
mod resources;
mod timer;
mod popover;
mod topbar;
mod ui;

use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, GetMessageW, TranslateMessage, MSG};

fn main() -> windows::core::Result<()> {
    // Must happen before any window exists, otherwise Windows blurry-scales everything.
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)? };

    island::init()?;
    topbar::init()?; // created after the island, then the island is lifted back on top
    island::raise();
    dock::init()?; // replaces the Windows taskbar

    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    dock::shutdown(); // bring the Windows taskbar back
    topbar::shutdown(); // give the reserved screen space back
    Ok(())
}
