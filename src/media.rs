//! What's playing, from Windows' system media controls (Spotify, browsers, etc.).
//! A background thread polls once a second and posts a message to the island when
//! something changed. The UI thread never blocks on WinRT.

use std::sync::Mutex;
use std::time::Duration;

use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

/// Sent to the island window when `latest()` has new data.
pub const WM_MEDIA: u32 = WM_APP + 1;

#[derive(Clone, PartialEq)]
pub struct MediaInfo {
    pub title: String,
    pub artist: String,
    pub playing: bool,
    /// False when no app is publishing media info at all.
    pub active: bool,
}

impl MediaInfo {
    pub const EMPTY: MediaInfo =
        MediaInfo { title: String::new(), artist: String::new(), playing: false, active: false };
}

static LATEST: Mutex<MediaInfo> = Mutex::new(MediaInfo::EMPTY);

pub fn latest() -> MediaInfo {
    LATEST.lock().map(|g| g.clone()).unwrap_or(MediaInfo::EMPTY)
}

/// `hwnd` is passed as a plain integer so it can move to the thread.
pub fn start(hwnd: isize) {
    std::thread::spawn(move || {
        unsafe {
            let _ = RoInitialize(RO_INIT_MULTITHREADED);
        }
        let _ = poll_loop(hwnd);
    });
}

fn read(mgr: &Manager) -> windows::core::Result<MediaInfo> {
    let session = mgr.GetCurrentSession()?;
    let props = session.TryGetMediaPropertiesAsync()?.get()?;
    let status = session.GetPlaybackInfo()?.PlaybackStatus()?;
    Ok(MediaInfo {
        title: props.Title()?.to_string(),
        artist: props.Artist()?.to_string(),
        playing: status == Status::Playing,
        active: true,
    })
}

fn poll_loop(hwnd: isize) -> windows::core::Result<()> {
    let mgr = Manager::RequestAsync()?.get()?;
    let mut last = MediaInfo::EMPTY;
    loop {
        // No session (nothing open) is an Err, which just means "nothing playing".
        let info = read(&mgr).unwrap_or(MediaInfo::EMPTY);
        if info != last {
            if let Ok(mut g) = LATEST.lock() {
                *g = info.clone();
            }
            last = info;
            unsafe {
                let _ = PostMessageW(HWND(hwnd as *mut _), WM_MEDIA, WPARAM(0), LPARAM(0));
            }
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}
