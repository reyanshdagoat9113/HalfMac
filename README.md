# my-windows

Personal project: macOS-style shell pieces for Windows 11, written in Rust. Private, for my own use.

Inspired by the look of WacOS, but all code here is written from scratch.

## Run (on Windows 11)

Needs Rust with the MSVC toolchain.

```
cargo run --release
```

## Top bar

A slim, fully transparent bar across the top of your main screen (only the items are drawn, with a soft shadow so
they stay readable on bright wallpapers), with the island floating in its exact middle like a notch.

- Left: a logo button (opens Start) and the name of the app in front.
- Right: volume, Bluetooth and brightness icons, Wi-Fi (signal bars), battery (turns green charging, red when low) and the date/time. Click them to open
  the Windows network panel, battery settings, or notification center.
- Liquid glass: the left and right groups sit on frosted capsules (the screen behind is captured, blurred, tinted,
  with a bright rim). Scroll on the volume or brightness icon to change it; click any of the three to open the
  quick-settings panel (Bluetooth switch, volume and brightness sliders; Esc or a click outside closes it).
  Brightness only works on laptop screens (external monitors don't expose it) and the icon is hidden otherwise.
- The up-arrow at the left of the right group drops down your tray apps right below it (read from Windows'
  notification-icon list, shown with each app's own icon). Click one to start / bring forward that app. Windows
  doesn't allow showing other apps' live tray icons or menus, so this is the closest it gets.
- The island uses the same acrylic glass: nearly solid while resting, more see-through when expanded.
- It reserves its own strip, so maximized windows stop below it. It hides (together with the island) while a
  fullscreen app is in front, and gives the space back when you quit.
- Light: no polling loop. One timer ticks on the minute, a focus event updates the app name, and it only redraws
  when something changed. The font is shared with the island, so it costs no extra memory.
- Set `CLOCK_24H` at the top of `src/topbar.rs` for 12-hour time, or `SHADOW_ALPHA` to change the text shadow.

## Island

Hover the island to expand it. Right-click it to quit.

Four pages. Switch with the mouse wheel, or click the tab icons on the right edge (each is a full-height 32x19 dp button).

| Page | What it does |
|---|---|
| Media | Album art, title, artist, previous / play-pause / next |
| Timer | Tap 5m, 10m or 25m to start, `+1m` to add time, play/pause, stop. Shows the countdown in the small island, beeps and pops open when done |
| Tray | Drop files on the island to park them. Drag a chip out to any app or folder, click to open, right-click to remove, x to clear |
| Claude | Button to open the Claude app (also `Ctrl+Alt+C`), plus your real 5-hour and weekly usage: percent used and time until reset |

Usage comes from Anthropic's usage endpoint (unofficial, the one behind Claude's Usage page), using the
sign-in token Claude Code keeps in `~/.claude/.credentials.json`. It is one read-only request every 5 minutes
(and when you open the page, at most every 30 s). The token stays in memory, is never saved or sent
anywhere else, and is never refreshed by this app (that could sign Claude Code out). If it expired, the page
says "Login expired": use Claude Code once to renew it. If the endpoint changes, the page shows the HTTP status.

## Kept light

- Nothing runs while idle: the animation timer only runs while the pill moves, the 500 ms clock only
  while a timer counts down.
- One reused drawing buffer, no web views, no UI framework.
- Tray keeps file paths only (never reads or copies files).
- Usage check is a single small request every 5 minutes on a low-priority thread, using Windows' built-in WinHTTP.

## Layout

| File | What it does |
|---|---|
| `src/main.rs` | Entry point, DPI setup |
| `src/topbar.rs` | Top bar: app name, Wi-Fi, battery, clock |
| `src/glass.rs` | Glass look: capture, blur, tint, rim |
| `src/controls.rs` | Volume, brightness, Bluetooth |
| `src/traypanel.rs` | Tray drop-down under the arrow |
| `src/popover.rs` | Quick-settings panel |
| `src/icons.rs` | Speaker, sun, Bluetooth icons |
| `src/canvas.rs` | Pixel buffer for layered windows |
| `src/island.rs` | Dynamic island window (layered, topmost, per-pixel alpha) |
| `src/media.rs` | Now-playing info from Windows media controls (background thread) |
| `src/text.rs` | Text drawing (fontdue + Segoe UI) |
| `src/timer.rs` | Timer state and page |
| `src/tray.rs` | File tray: drop in, drag out |
| `src/claude.rs` | Claude button and usage limits (WinHTTP) |
| `src/ui.rs` | Shared drawing helpers and icons |
| `src/spring.rs` | Spring animation used everywhere |
| `src/draw.rs` | Drawing helpers (rounded rect) |

## Roadmap

1. [x] Island: pill, hover expand, spring animation
2. [x] Island content: text + now-playing (Windows media session API)
   - [x] album art, play/pause/skip buttons
   - [x] timers, file tray, Claude button + Claude Code usage
3. [x] Top bar: reserves screen space, app name, Wi-Fi, battery, clock
4. [ ] Dock: pinned apps, icons, hover zoom
5. [ ] Dock: running-app tracking, hide the Windows taskbar
6. [ ] Polish: blur/glass, auto-hide, fullscreen detection, multi-monitor

## Notes

- The Claude starburst in `assets/claude.png` is Anthropic's logo (from the Simple Icons set), used here only to mark the Claude launcher in a personal tool.
- To see usage limits you must be signed in to Claude Code (a terminal login, separate from the Claude chat app): install it with `irm https://claude.ai/install.ps1 | iex` in PowerShell, run `claude`, and sign in with your Claude account in the browser window it opens.
- All text is Inter (SIL Open Font License, `assets/Inter-LICENSE.txt`). Regular and SemiBold are trimmed to Latin
  characters and embedded in the exe (about 26 KB each), so nothing needs installing. Digits in timers use a
  fixed width so they don't wobble as they tick.
