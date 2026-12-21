# my-windows

Personal project: macOS-style shell pieces for Windows 11, written in Rust. Private, for my own use.

Inspired by the look of WacOS, but all code here is written from scratch.

## Run (on Windows 11)

Needs Rust with the MSVC toolchain.

```
cargo run --release
```

Hover the island to expand it. Right-click it to quit.

## Layout

| File | What it does |
|---|---|
| `src/main.rs` | Entry point, DPI setup |
| `src/island.rs` | Dynamic island window (layered, topmost, per-pixel alpha) |
| `src/spring.rs` | Spring animation used everywhere |
| `src/draw.rs` | Drawing helpers (rounded rect) |

## Roadmap

1. [x] Island: pill, hover expand, spring animation
2. [ ] Island content: text + media info (Windows media session API), timers
3. [ ] Top bar: AppBar window that reserves screen space, clock/battery/wifi
4. [ ] Dock: pinned apps, icons, hover zoom
5. [ ] Dock: running-app tracking, hide the Windows taskbar
6. [ ] Polish: blur/glass, auto-hide, fullscreen detection, multi-monitor
