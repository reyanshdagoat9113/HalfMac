// No console window in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod claude;
mod draw;
mod island;
mod media;
mod spring;
mod text;
mod timer;
mod tray;
mod ui;

use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};

fn main() -> windows::core::Result<()> {
    // Must happen before any window exists, otherwise Windows blurry-scales everything.
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)? };

    // Step 1: the island. The top bar and dock will get their own modules next to this one.
    island::run()
}
