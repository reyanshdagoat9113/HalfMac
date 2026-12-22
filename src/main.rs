// No console window in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod canvas;
mod ai;
mod controls;
mod dock;
mod draw;
mod glass;
mod icons;
mod island;
mod media;
mod menu;
mod spring;
mod startup;
mod text;
mod resources;
mod timer;
mod popover;
mod preview;
mod aipanel;
mod settings;
mod topbar;
mod ui;

use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, GetMessageW, TranslateMessage, MSG};

fn main() -> windows::core::Result<()> {
    // `HalfMac.exe --restore`: bring the Windows taskbar back (if a crash ever left it hidden) and exit.
    if std::env::args().any(|a| a == "--restore") {
        dock::restore_taskbar();
        return Ok(());
    }

    // Only one copy at a time (matters with start-at-login).
    unsafe {
        let _ = windows::Win32::System::Threading::CreateMutexW(None, false, windows::core::w!("Local\\HalfMac-single-instance"));
        if windows::Win32::Foundation::GetLastError() == windows::Win32::Foundation::ERROR_ALREADY_EXISTS {
            return Ok(());
        }
    }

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
