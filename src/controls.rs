//! Volume, screen brightness and Bluetooth: tiny wrappers over the Windows APIs.
//!
//! Nothing here polls. Values are read when the quick-settings panel opens (and when you
//! scroll on a bar icon); Bluetooth runs on a short-lived helper thread because the radio
//! API is async, and tells the top bar with `WM_CONTROLS` when it has an answer.

use std::ffi::c_void;
use std::mem::size_of;
use std::sync::Mutex;

use windows::core::w;
use windows::Devices::Radios::{Radio, RadioAccessStatus, RadioKind, RadioState};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{eMultimedia, eRender, IMMDeviceEnumerator, MMDeviceEnumerator};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

/// Posted to the top bar when Bluetooth state changed.
pub const WM_CONTROLS: u32 = WM_APP + 4;

// ---------------------------------------------------------------- volume

fn endpoint() -> Option<IAudioEndpointVolume> {
    unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let dev = en.GetDefaultAudioEndpoint(eRender, eMultimedia).ok()?;
        dev.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None).ok()
    }
}

/// (level 0..1, muted) of the default speakers.
pub fn volume() -> Option<(f32, bool)> {
    let ep = endpoint()?;
    unsafe {
        let v = ep.GetMasterVolumeLevelScalar().ok()?;
        let m = ep.GetMute().map(|b| b.as_bool()).unwrap_or(false);
        Some((v.clamp(0.0, 1.0), m))
    }
}

pub fn set_volume(v: f32) {
    if let Some(ep) = endpoint() {
        unsafe {
            let _ = ep.SetMasterVolumeLevelScalar(v.clamp(0.0, 1.0), std::ptr::null());
            if v > 0.0 {
                let _ = ep.SetMute(false, std::ptr::null());
            }
        }
    }
}

pub fn set_mute(m: bool) {
    if let Some(ep) = endpoint() {
        unsafe {
            let _ = ep.SetMute(m, std::ptr::null());
        }
    }
}

// ---------------------------------------------------------------- brightness
//
// The laptop panel answers a few IOCTLs on "\\.\LCD". External monitors don't, so on a desktop
// PC `brightness()` is None and the panel shows the slider as unavailable.

const IOCTL_QUERY_SUPPORTED: u32 = 0x0023_0494;
const IOCTL_QUERY_DISPLAY: u32 = 0x0023_0498;
const IOCTL_SET_DISPLAY: u32 = 0x0023_049C;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct DisplayBrightness {
    policy: u8, // 1 = AC, 2 = DC, 3 = both
    ac: u8,
    dc: u8,
}

fn lcd() -> Option<HANDLE> {
    unsafe {
        CreateFileW(
            w!("\\\\.\\LCD"),
            0xC000_0000, // GENERIC_READ | GENERIC_WRITE
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
        .ok()
    }
}

fn levels(h: HANDLE) -> Vec<u8> {
    let mut buf = [0u8; 256];
    let mut got = 0u32;
    unsafe {
        let ok = DeviceIoControl(
            h,
            IOCTL_QUERY_SUPPORTED,
            None,
            0,
            Some(buf.as_mut_ptr() as *mut c_void),
            buf.len() as u32,
            Some(&mut got),
            None,
        )
        .is_ok();
        if !ok {
            return Vec::new();
        }
    }
    buf[..got as usize].to_vec()
}

/// Current brightness 0..1, or None if this screen can't be controlled.
pub fn brightness() -> Option<f32> {
    let h = lcd()?;
    let out = (|| unsafe {
        let lv = levels(h);
        let max = *lv.iter().max()? as f32;
        let mut cur = DisplayBrightness::default();
        let mut got = 0u32;
        DeviceIoControl(
            h,
            IOCTL_QUERY_DISPLAY,
            None,
            0,
            Some(&mut cur as *mut _ as *mut c_void),
            size_of::<DisplayBrightness>() as u32,
            Some(&mut got),
            None,
        )
        .ok()?;
        let now = if is_on_battery() { cur.dc } else { cur.ac } as f32;
        Some((now / max.max(1.0)).clamp(0.0, 1.0))
    })();
    unsafe {
        let _ = CloseHandle(h);
    }
    out
}

fn is_on_battery() -> bool {
    use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    let mut st = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut st).is_ok() && st.ACLineStatus == 0 }
}

pub fn set_brightness(v: f32) {
    let Some(h) = lcd() else { return };
    unsafe {
        let lv = levels(h);
        if let Some(&max) = lv.iter().max() {
            // Snap to the nearest level the panel supports.
            let want = (v.clamp(0.0, 1.0) * max as f32).round() as i32;
            if let Some(&best) = lv.iter().min_by_key(|l| (**l as i32 - want).abs()) {
                let b = DisplayBrightness { policy: 3, ac: best, dc: best };
                let mut got = 0u32;
                let _ = DeviceIoControl(
                    h,
                    IOCTL_SET_DISPLAY,
                    Some(&b as *const _ as *const c_void),
                    size_of::<DisplayBrightness>() as u32,
                    None,
                    0,
                    Some(&mut got),
                    None,
                );
            }
        }
        let _ = CloseHandle(h);
    }
}

// ---------------------------------------------------------------- bluetooth

#[derive(Clone, Copy, PartialEq)]
pub enum Bt {
    /// Not asked yet.
    Unknown,
    /// No Bluetooth radio (or access denied).
    Missing,
    On,
    Off,
}

static BT: Mutex<Bt> = Mutex::new(Bt::Unknown);

pub fn bt() -> Bt {
    *BT.lock().unwrap()
}

fn find_radio() -> Option<Radio> {
    if Radio::RequestAccessAsync().ok()?.get().ok()? != RadioAccessStatus::Allowed {
        return None;
    }
    let radios = Radio::GetRadiosAsync().ok()?.get().ok()?;
    radios.into_iter().find(|r| r.Kind().map(|k| k == RadioKind::Bluetooth).unwrap_or(false))
}

fn read_state(r: &Radio) -> Bt {
    match r.State() {
        Ok(RadioState::On) => Bt::On,
        Ok(RadioState::Off) => Bt::Off,
        _ => Bt::Missing,
    }
}

fn notify(hwnd: isize) {
    unsafe {
        let _ = PostMessageW(HWND(hwnd as *mut c_void), WM_CONTROLS, WPARAM(0), LPARAM(0));
    }
}

/// Look up the current Bluetooth state in the background; `hwnd` gets `WM_CONTROLS` after.
pub fn bt_refresh(hwnd: isize) {
    std::thread::spawn(move || {
        unsafe {
            let _ = RoInitialize(RO_INIT_MULTITHREADED);
        }
        let st = find_radio().map(|r| read_state(&r)).unwrap_or(Bt::Missing);
        *BT.lock().unwrap() = st;
        notify(hwnd);
    });
}

/// Turn Bluetooth on or off. The state flips at once in the UI; the real result follows.
pub fn bt_set(on: bool, hwnd: isize) {
    *BT.lock().unwrap() = if on { Bt::On } else { Bt::Off };
    std::thread::spawn(move || {
        unsafe {
            let _ = RoInitialize(RO_INIT_MULTITHREADED);
        }
        let st = match find_radio() {
            Some(r) => {
                let want = if on { RadioState::On } else { RadioState::Off };
                if let Ok(op) = r.SetStateAsync(want) {
                    let _ = op.get();
                }
                read_state(&r)
            }
            None => Bt::Missing,
        };
        *BT.lock().unwrap() = st;
        notify(hwnd);
    });
}
