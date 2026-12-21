//! What's playing, from Windows' system media controls (Spotify, browsers, etc.),
//! plus play/pause/skip commands.
//! A background thread polls once a second and posts a message to the island when
//! something changed. The UI thread never blocks on WinRT.

use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use image::imageops::FilterType;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionMediaProperties as Props,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
};
use windows::Storage::Streams::DataReader;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

/// Sent to the island window when `latest()` has new data.
pub const WM_MEDIA: u32 = WM_APP + 1;

/// Album art, already cropped square, resized and premultiplied (RGBA).
pub struct Art {
    pub size: u32,
    pub rgba: Vec<u8>,
}
const ART_SIZE: u32 = 128;

#[derive(Clone)]
pub struct MediaInfo {
    pub title: String,
    pub artist: String,
    pub playing: bool,
    /// False when no app is publishing media info at all.
    pub active: bool,
    pub art: Option<Arc<Art>>,
}

impl MediaInfo {
    pub const EMPTY: MediaInfo = MediaInfo {
        title: String::new(),
        artist: String::new(),
        playing: false,
        active: false,
        art: None,
    };
}

impl PartialEq for MediaInfo {
    fn eq(&self, o: &Self) -> bool {
        self.title == o.title
            && self.artist == o.artist
            && self.playing == o.playing
            && self.active == o.active
            && match (&self.art, &o.art) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                _ => false,
            }
    }
}

#[derive(Clone, Copy)]
pub enum Cmd {
    PlayPause,
    Next,
    Prev,
}

static LATEST: Mutex<MediaInfo> = Mutex::new(MediaInfo::EMPTY);
static TX: OnceLock<Sender<Cmd>> = OnceLock::new();

pub fn latest() -> MediaInfo {
    LATEST.lock().map(|g| g.clone()).unwrap_or(MediaInfo::EMPTY)
}

/// Ask the media thread to control the current player.
pub fn send(cmd: Cmd) {
    if let Some(tx) = TX.get() {
        let _ = tx.send(cmd);
    }
}

/// `hwnd` is passed as a plain integer so it can move to the thread.
pub fn start(hwnd: isize) {
    let (tx, rx) = channel();
    let _ = TX.set(tx);
    std::thread::spawn(move || {
        unsafe {
            let _ = RoInitialize(RO_INIT_MULTITHREADED);
        }
        let _ = poll_loop(hwnd, rx);
    });
}

fn exec(mgr: &Manager, cmd: Cmd) {
    if let Ok(s) = mgr.GetCurrentSession() {
        let _ = match cmd {
            Cmd::PlayPause => s.TryTogglePlayPauseAsync().and_then(|o| o.get()),
            Cmd::Next => s.TrySkipNextAsync().and_then(|o| o.get()),
            Cmd::Prev => s.TrySkipPreviousAsync().and_then(|o| o.get()),
        };
    }
}

fn fetch_art(props: &Props) -> Option<Arc<Art>> {
    let stream = props.Thumbnail().ok()?.OpenReadAsync().ok()?.get().ok()?;
    let size = stream.Size().ok()?;
    if size == 0 || size > 8_000_000 {
        return None;
    }
    let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0).ok()?).ok()?;
    reader.LoadAsync(size as u32).ok()?.get().ok()?;
    let mut buf = vec![0u8; size as usize];
    reader.ReadBytes(&mut buf).ok()?;

    let img = image::load_from_memory(&buf).ok()?;
    let (w, h) = (img.width(), img.height());
    let side = w.min(h);
    let mut rgba = img
        .crop_imm((w - side) / 2, (h - side) / 2, side, side)
        .resize_exact(ART_SIZE, ART_SIZE, FilterType::Triangle)
        .to_rgba8()
        .into_raw();
    // tiny-skia wants premultiplied alpha.
    for px in rgba.chunks_exact_mut(4) {
        let a = px[3] as u32;
        for c in &mut px[..3] {
            *c = (*c as u32 * a / 255) as u8;
        }
    }
    Some(Arc::new(Art { size: ART_SIZE, rgba }))
}

fn poll_loop(hwnd: isize, rx: Receiver<Cmd>) -> windows::core::Result<()> {
    let mgr = Manager::RequestAsync()?.get()?;
    let mut last = MediaInfo::EMPTY;

    // Art is fetched once per track (retried a few times, some players add it late).
    let mut art_key = String::new();
    let mut art: Option<Arc<Art>> = None;
    let mut art_tries = 0;

    let mut wait = Duration::from_secs(1);
    loop {
        let mut info = MediaInfo::EMPTY;
        // No session (nothing open) is an Err, which just means "nothing playing".
        if let Ok(session) = mgr.GetCurrentSession() {
            if let (Ok(op), Ok(pb)) = (session.TryGetMediaPropertiesAsync(), session.GetPlaybackInfo()) {
                if let (Ok(props), Ok(status)) = (op.get(), pb.PlaybackStatus()) {
                    info.title = props.Title().map(|t| t.to_string()).unwrap_or_default();
                    info.artist = props.Artist().map(|t| t.to_string()).unwrap_or_default();
                    info.playing = status == Status::Playing;
                    info.active = true;

                    let key = format!("{}\u{1}{}", info.title, info.artist);
                    if key != art_key {
                        art_key = key;
                        art = None;
                        art_tries = 0;
                    }
                    if art.is_none() && art_tries < 6 {
                        art_tries += 1;
                        art = fetch_art(&props);
                    }
                    info.art = art.clone();
                }
            }
        }

        if info != last {
            if let Ok(mut g) = LATEST.lock() {
                *g = info.clone();
            }
            last = info;
            unsafe {
                let _ = PostMessageW(HWND(hwnd as *mut _), WM_MEDIA, WPARAM(0), LPARAM(0));
            }
        }

        // Wake up early for a button press; re-poll soon after so the UI catches the change.
        wait = match rx.recv_timeout(wait) {
            Ok(cmd) => {
                exec(&mgr, cmd);
                Duration::from_millis(250)
            }
            Err(_) => Duration::from_secs(1),
        };
    }
}
