//! File tray: drop files on the island to park them, drag them back out anywhere.
//! Only the paths are stored (a few bytes each); nothing is copied or read.
//! Drop-in uses an OLE drop target, drag-out uses a standard shell data object, so
//! Explorer, browsers, chat apps etc. all accept the files like a normal drag.

use std::ptr::null_mut;

use windows::core::{implement, Result, PCWSTR};
use windows::Win32::Foundation::{BOOL, DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, POINTL, S_OK};
use windows::Win32::System::Com::{CoTaskMemFree, IDataObject, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
use windows::Win32::System::Ole::{
    DoDragDrop, IDropSource, IDropSource_Impl, IDropTarget, IDropTarget_Impl, ReleaseStgMedium, CF_HDROP,
    DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE,
};
use windows::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Shell::{DragQueryFileW, SHCreateDataObject, SHParseDisplayName, HDROP};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;

use crate::ui::{Ctx, Hit, ACCENT};

const MAX_ITEMS: usize = 12;
const VISIBLE: usize = 4;
const CHIP: f32 = 44.0;
const CHIP_X: f32 = 20.0;
const CHIP_Y: f32 = 22.0;
const CHIP_STEP: f32 = 50.0;
const CLEAR: (f32, f32) = (246.0, 44.0);

pub struct Item {
    pub path: String,
    label: String,
    color: [u8; 3],
}

pub struct Tray {
    pub items: Vec<Item>,
}

impl Tray {
    pub const fn new() -> Self {
        Self { items: Vec::new() }
    }

    pub fn add(&mut self, path: String) {
        if self.items.len() >= MAX_ITEMS || self.items.iter().any(|i| i.path == path) {
            return;
        }
        let p = std::path::Path::new(&path);
        let label = if p.is_dir() {
            "DIR".to_string()
        } else {
            p.extension().and_then(|e| e.to_str()).unwrap_or("FILE").to_uppercase().chars().take(4).collect()
        };
        let hue = label.bytes().fold(7u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32)) % 360;
        self.items.push(Item { path, label, color: hsl(hue as f32, 0.42, 0.40) });
    }

    pub fn remove_path(&mut self, path: &str) {
        self.items.retain(|i| i.path != path);
    }

    pub fn clear(&mut self) {
        self.items.clear();
    }
}

fn hsl(h: f32, s: f32, l: f32) -> [u8; 3] {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = l - c / 2.0;
    let (r, g, b) = match (h / 60.0) as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    [((r + m) * 255.0) as u8, ((g + m) * 255.0) as u8, ((b + m) * 255.0) as u8]
}

pub fn hit(t: &Tray, lx: f32, ly: f32) -> Option<Hit> {
    for i in 0..t.items.len().min(VISIBLE) {
        let x = CHIP_X + CHIP_STEP * i as f32;
        if lx >= x && lx <= x + CHIP && ly >= CHIP_Y && ly <= CHIP_Y + CHIP {
            return Some(Hit::Tray(i));
        }
    }
    if !t.items.is_empty() && ((lx - CLEAR.0).powi(2) + (ly - CLEAR.1).powi(2)).sqrt() <= 13.0 {
        return Some(Hit::TrayClear);
    }
    None
}

pub fn draw(c: &mut Ctx, t: &Tray, hover: Option<Hit>, drag_over: bool) {
    if t.items.is_empty() {
        if c.fits(74.0) {
            let a = if drag_over { 200 } else { 60 };
            let (x, y) = c.pt(18.0, 14.0);
            let s = c.s;
            if let Some(p) = crate::draw::rounded_rect(x, y, 240.0 * s, 60.0 * s, 16.0 * s) {
                let col = if drag_over { [ACCENT[0], ACCENT[1], ACCENT[2], a] } else { [255, 255, 255, a] };
                c.stroke(&p, 1.3, col, true);
            }
            let msg = if drag_over { "Release to add" } else { "Drop files here" };
            c.text_c(msg, 138.0, 49.0, 14.0, [255, 255, 255], if drag_over { 0.95 } else { 0.5 });
        }
        return;
    }

    if !c.fits(CHIP_Y + CHIP) {
        return;
    }
    for (i, it) in t.items.iter().take(VISIBLE).enumerate() {
        let x = CHIP_X + CHIP_STEP * i as f32;
        let lift = if hover == Some(Hit::Tray(i)) { 18 } else { 0 };
        let col = [it.color[0].saturating_add(lift), it.color[1].saturating_add(lift), it.color[2].saturating_add(lift), 255];
        c.rrect(x, CHIP_Y, CHIP, CHIP, 12.0, col);
        let size = if it.label.len() > 3 { 10.5 } else { 12.0 };
        c.set_style(true, false);
        c.text_c(&it.label, x + CHIP / 2.0, CHIP_Y + CHIP / 2.0 + 4.3, size, [255, 255, 255], 0.95);
        c.set_style(false, false);
    }
    if t.items.len() > VISIBLE {
        let more = format!("+{}", t.items.len() - VISIBLE);
        c.text(&more, CHIP_X + CHIP_STEP * VISIBLE as f32 + 2.0, 49.0, 13.0, [170, 170, 175], 1.0, 24.0);
    }

    // Clear-all button: a small "x".
    let a = if hover == Some(Hit::TrayClear) { 255 } else { 140 };
    let (cx, cy) = c.pt(CLEAR.0, CLEAR.1);
    let r = 4.0 * c.s;
    let mut pb = tiny_skia::PathBuilder::new();
    pb.move_to(cx - r, cy - r);
    pb.line_to(cx + r, cy + r);
    pb.move_to(cx + r, cy - r);
    pb.line_to(cx - r, cy + r);
    if let Some(p) = pb.finish() {
        c.stroke(&p, 1.7, [210, 210, 215, a], false);
    }
}

// ---------------------------------------------------------------- drop in

#[implement(IDropTarget)]
pub struct DropTarget;

#[allow(non_snake_case)]
impl IDropTarget_Impl for DropTarget_Impl {
    fn DragEnter(
        &self,
        _data: Option<&IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        _pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        let accept = crate::island::drag_enter();
        unsafe { *effect = if accept { DROPEFFECT_COPY } else { DROPEFFECT_NONE } };
        Ok(())
    }

    fn DragOver(&self, _keys: MODIFIERKEYS_FLAGS, _pt: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        let accept = crate::island::drag_accepting();
        unsafe { *effect = if accept { DROPEFFECT_COPY } else { DROPEFFECT_NONE } };
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        crate::island::drag_leave();
        Ok(())
    }

    fn Drop(
        &self,
        data: Option<&IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        _pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        let files = data.map(files_from).unwrap_or_default();
        let accept = crate::island::drop_files(files);
        unsafe { *effect = if accept { DROPEFFECT_COPY } else { DROPEFFECT_NONE } };
        Ok(())
    }
}

fn files_from(data: &IDataObject) -> Vec<String> {
    let mut out = Vec::new();
    unsafe {
        let fmt = FORMATETC {
            cfFormat: CF_HDROP.0,
            ptd: null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        };
        let Ok(mut medium) = data.GetData(&fmt) else { return out };
        let hdrop = HDROP(medium.u.hGlobal.0);
        let n = DragQueryFileW(hdrop, u32::MAX, None);
        for i in 0..n {
            let len = DragQueryFileW(hdrop, i, None) as usize;
            let mut buf = vec![0u16; len + 1];
            DragQueryFileW(hdrop, i, Some(&mut buf));
            out.push(String::from_utf16_lossy(&buf[..len]));
        }
        ReleaseStgMedium(&mut medium);
    }
    out
}

// ---------------------------------------------------------------- drag out

#[implement(IDropSource)]
struct DropSource;

#[allow(non_snake_case)]
impl IDropSource_Impl for DropSource_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> windows::core::HRESULT {
        if escape.as_bool() {
            DRAGDROP_S_CANCEL
        } else if keys.0 & MK_LBUTTON.0 == 0 {
            DRAGDROP_S_DROP
        } else {
            S_OK
        }
    }

    fn GiveFeedback(&self, _effect: DROPEFFECT) -> windows::core::HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

/// Start a normal shell drag of one file. Blocks until the drag ends.
/// Returns true if somebody accepted it.
pub fn drag_out(path: &str) -> bool {
    unsafe {
        let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let mut pidl: *mut ITEMIDLIST = null_mut();
        if SHParseDisplayName(PCWSTR(wide.as_ptr()), None, &mut pidl, 0, None).is_err() || pidl.is_null() {
            return false;
        }
        let list = [pidl as *const ITEMIDLIST];
        let data: Result<IDataObject> = SHCreateDataObject(None, Some(&list), None);
        CoTaskMemFree(Some(pidl as *const _));
        let Ok(data) = data else { return false };

        let source: IDropSource = DropSource.into();
        let mut effect = DROPEFFECT_NONE;
        let hr = DoDragDrop(&data, &source, DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK, &mut effect);
        hr == DRAGDROP_S_DROP && effect != DROPEFFECT_NONE
    }
}
