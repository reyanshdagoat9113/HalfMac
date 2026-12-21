# my-windows

Personal project: macOS-style shell pieces for Windows 11, written in Rust. Private, for my own use.

Inspired by the look of WacOS, but all code here is written from scratch.

## Run (on Windows 11)

Needs Rust with the MSVC toolchain.

```
cargo run --release
```

Hover the island to expand it. Right-click it to quit.

Four pages. Switch with the mouse wheel, or click the tab icons on the right edge (each is a full-height 24x16 dp button).

| Page | What it does |
|---|---|
| Media | Album art, title, artist, previous / play-pause / next |
| Timer | Tap 5m, 10m or 25m to start, `+1m` to add time, play/pause, stop. Shows the countdown in the small island, beeps and pops open when done |
| Tray | Drop files on the island to park them. Drag a chip out to any app or folder, click to open, right-click to remove, x to clear |
| Claude | Button to open the Claude app (also `Ctrl+Alt+C`), plus Claude Code usage: tokens in the current 5-hour block, time until it resets, last 7 days |

Claude usage is read from Claude Code's local logs (`~/.claude/projects`). It counts input,
output and cache-write tokens. There is no exact plan limit available locally, so the bar compares
the current 5-hour block with your biggest block in the last 30 days.

## Kept light

- Nothing runs while idle: the animation timer only runs while the pill moves, the 500 ms clock only
  while a timer counts down.
- One reused drawing buffer, no web views, no UI framework.
- Tray keeps file paths only (never reads or copies files).
- Usage scanner wakes once a minute at low priority and reads only newly appended log bytes.

## Layout

| File | What it does |
|---|---|
| `src/main.rs` | Entry point, DPI setup |
| `src/island.rs` | Dynamic island window (layered, topmost, per-pixel alpha) |
| `src/media.rs` | Now-playing info from Windows media controls (background thread) |
| `src/text.rs` | Text drawing (fontdue + Segoe UI) |
| `src/timer.rs` | Timer state and page |
| `src/tray.rs` | File tray: drop in, drag out |
| `src/claude.rs` | Claude button and Claude Code usage scanner |
| `src/ui.rs` | Shared drawing helpers and icons |
| `src/spring.rs` | Spring animation used everywhere |
| `src/draw.rs` | Drawing helpers (rounded rect) |

## Roadmap

1. [x] Island: pill, hover expand, spring animation
2. [x] Island content: text + now-playing (Windows media session API)
   - [x] album art, play/pause/skip buttons
   - [x] timers, file tray, Claude button + Claude Code usage
3. [ ] Top bar: AppBar window that reserves screen space, clock/battery/wifi
4. [ ] Dock: pinned apps, icons, hover zoom
5. [ ] Dock: running-app tracking, hide the Windows taskbar
6. [ ] Polish: blur/glass, auto-hide, fullscreen detection, multi-monitor
