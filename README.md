# my-windows

Personal project: macOS-style shell pieces for Windows 11, written in Rust. Private, for my own use.

Inspired by the look of WacOS, but all code here is written from scratch.

## Run (on Windows 11)

Needs Rust with the MSVC toolchain.

```
cargo run --release
```

Hover the island to expand it. Click the buttons to play/pause/skip. Right-click it to quit.

## Layout

| File | What it does |
|---|---|
| `src/main.rs` | Entry point, DPI setup |
| `src/island.rs` | Dynamic island window (layered, topmost, per-pixel alpha) |
| `src/media.rs` | Now-playing info from Windows media controls (background thread) |
| `src/text.rs` | Text drawing (fontdue + Segoe UI) |
| `src/spring.rs` | Spring animation used everywhere |
| `src/draw.rs` | Drawing helpers (rounded rect) |

## Roadmap

1. [x] Island: pill, hover expand, spring animation
2. [x] Island content: text + now-playing (Windows media session API)
   - [x] album art, play/pause/skip buttons
   - [ ] timers
3. [ ] Top bar: AppBar window that reserves screen space, clock/battery/wifi
4. [ ] Dock: pinned apps, icons, hover zoom
5. [ ] Dock: running-app tracking, hide the Windows taskbar
6. [ ] Polish: blur/glass, auto-hide, fullscreen detection, multi-monitor
