# HalfMac

Personal project: macOS-style shell pieces for Windows 11, written in Rust. Private, for my own use.

Inspired by the look of WacOS, but all code here is written from scratch.

## Get it (GitHub Releases)

Each release has a single `HalfMac.exe` (no installer, no extra files, runs on any Windows 11 PC).

1. Download `HalfMac.exe` from the repo's **Releases** page and put it somewhere permanent (e.g. `C:\\Tools\\HalfMac\\`).
2. Double-click it. The first time, Windows SmartScreen says "Windows protected your PC" (the exe isn't signed):
   click **More info**, then **Run anyway**.
3. Right-click the empty part of the dock and tick **Start at Login** to have it come up after every restart.
4. Update: quit it (dock right-click > **Quit HalfMac**), replace the exe with the new one, run it.

If the Windows taskbar is ever stuck hidden (for example after a crash), run `HalfMac.exe --restore`.

### Making a release

```
git tag v0.1.0
git push origin v0.1.0
```

That starts the **Release** workflow (`.github/workflows/release.yml`): it builds on a Windows runner (static C runtime,
icon embedded) and attaches `HalfMac.exe` and its SHA-256 to a new GitHub Release. You can also run it by hand from
the Actions tab to get the exe as a build artifact without publishing. The repo is private, so only you can download it.

## Run (on Windows 11)

Needs Rust with the MSVC toolchain.

```
cargo run --release
```

## Top bar

A slim, fully transparent bar across the top of your main screen (only the items are drawn, with a soft shadow so
they stay readable on bright wallpapers), with the island floating in its exact middle like a notch.

- Four buttons sit in fixed spots to the right of the app name (the name has its own room, so they never move): all windows (Win+Tab), switch window (goes through every open window in a fixed order, not most-recent-first), switch desktop (next one, and from the last back to the first) and new desktop (Ctrl+Win+D). Right-click switch window or switch desktop to go back.

- Left: a logo button (opens Start) and the name of the app in front.
- Right: volume, Bluetooth and brightness icons, Wi-Fi (signal bars), battery (turns green charging, red when low) and the date/time. Click them to open
  the Windows network panel, battery settings, or notification center.
- Click the volume, Bluetooth or brightness icon to open the quick-settings panel (Bluetooth switch, volume and
  brightness sliders; Esc or a click outside closes it). Scroll on the volume or brightness icon to change it.
  Brightness only works on laptop screens (external monitors don't expose it) and the icon is hidden otherwise.

**Multiple displays:** every connected display gets its own top bar, its own island and its own auto-hiding dock (each with that display's scale). The page, timer, media and limits are shared: they show the same thing everywhere, while each island expands on its own when you hover it. Plug or unplug a screen and HalfMac re-fits on its own.
- The island uses the same acrylic glass: nearly solid while resting, more see-through when expanded.
- It reserves its own strip, so maximized windows stop below it. It hides (together with the island) while a
  fullscreen app is in front, and gives the space back when you quit.
- Light: no polling loop. One timer ticks on the minute, a focus event updates the app name, and it only redraws
  when something changed. The font is shared with the island, so it costs no extra memory.
- Set `CLOCK_24H` at the top of `src/topbar.rs` for 12-hour time, or `SHADOW_ALPHA` to change the text shadow.

## Dock

A macOS-style dock that **replaces the Windows taskbar** and **auto-hides**: it stays out of sight, so windows get the
whole screen, and slides up when you touch the bottom edge of the screen (a 2 px invisible strip catches the mouse;
not while a mouse button is held, so dragging a window down there doesn't trigger it). It slides away again about half
a second after the mouse leaves it. While it's up it floats over your windows, with a fresh blur of what's behind it.
The Windows taskbar stays completely hidden the whole time. Nothing but app icons: no tray, clock, weather, language
or Wi-Fi. Hidden while a fullscreen app (game, video) is in front.

- Icons: your kept apps on the left; a thin divider; then apps that are open but not kept, and the Recycle Bin
  (empty/full icon) at the very end. A dot under an icon = open.
- Every icon is the app's real icon, asked from the shell (works for .exe, shortcuts and Store apps like Settings
  or Calculator), never a stand-in.
- Add / remove: right-click an icon for Keep in Dock / Remove from Dock / Close / Open (Recycle Bin: Empty).
  Right-click the dock's empty space for Add App to Dock... (pick an .exe or shortcut). The kept list is saved in
  `%LOCALAPPDATA%\\HalfMac\\pinned.txt` (first run starts from what was pinned to your Windows taskbar).
- Hover an app that has open windows for a moment and a card with live pictures of its windows pops up above the dock (Windows draws the pictures itself, so it costs no extra memory). Click a picture to bring that window up, middle-click to close it.
- Drag a kept app left or right to change its place; the new order is saved. (Apps that are only running, and the Recycle Bin, stay where they are.)
- Laid out like the Mac dock: big bare icons packed close, in a low capsule only a little taller than they are.
  They grow smoothly near the mouse (a short animation that only runs while they move) and a small frosted
  bubble with the app name appears above the hovered one.
- Look: fully see-through liquid glass: no tint and no blur, just a thin bright outline (strongest on top), a hint of
  sheen on the top, a faint inner edge glow and a little bounce light along the bottom.
- Click: opens the app, or brings its window forward (restores it if minimized).
- Light: no polling. Window open/close events (debounced) refresh the list; it only redraws on mouse movement.
- The taskbar can't pop back: it's auto-hidden, hidden, and a small watcher on Explorer's taskbar thread hides it
  again the moment it tries to slide in or show. How it was set before is saved in
  `%LOCALAPPDATA%\HalfMac\taskbar-state.txt`, so even after a crash the next clean quit restores it.
- Quitting (right-click the island) gives the Windows taskbar back. If the app ever crashes and the taskbar stays
  hidden, run `taskkill /f /im explorer.exe` then `explorer` (or sign out and in).
- Not yet: reordering by dragging, glass-styled menus (they're the native Windows menus for now).

## Island

Hover the island to expand it. Right-click it to quit.

Four pages. Switch with the mouse wheel, or click the tab icons on the right edge (each is a full-height 32x19 dp button).

| Page | What it does |
|---|---|
| Media | Album art, title, artist, previous / play-pause / next |
| Timer | Tap 2m, 5m, 10m or 20m to start, `+1m` to add time, play/pause, stop. Shows the countdown in the small island, beeps and pops open when done |
| Resources | Live CPU and memory graphs with the percentage (sampled once a second, only while this page is open) |
| AI | Button to open your AI tool (also `Ctrl+Alt+C`), plus its real 5-hour and weekly usage: percent used and time until reset. Pick **Claude**, **Codex** or **Antigravity** with the small gear at the top right: it opens a pop-up where you also set how often the limits refresh (2 / 5 / 10 / 30 min) and start-at-login |

Where the usage comes from (read-only, one request every few minutes and when you open the page, at most
every 30 s; tokens stay in memory and are never saved, sent anywhere else, or refreshed by this app):

- **Claude:** Anthropic's usage endpoint (unofficial), with the token Claude Code keeps in `~/.claude/.credentials.json`.
- **Codex:** ChatGPT's usage endpoint (unofficial), with the token the Codex CLI keeps in `~/.codex/auth.json`.
- **Antigravity:** Google has no token-based usage API, so HalfMac runs the supported command `agy usage --json`
  (Antigravity CLI 1.5.22 or newer, signed in with `agy login`) in a hidden window and reads the result.

If a token expired the page says "Login expired": use that tool once to renew it. If an endpoint changes, the page
shows a short reason.

## Kept light

- Nothing runs while idle: the animation timer only runs while the pill moves, the 500 ms clock only
  while a timer counts down.
- One reused drawing buffer, no web views, no UI framework.
- Usage check is a single small request every 5 minutes on a low-priority thread, using Windows' built-in WinHTTP.

## Layout

| File | What it does |
|---|---|
| `src/main.rs` | Entry point, DPI setup |
| `src/topbar.rs` | Top bar: app name, window buttons (all windows, switch window, switch desktop, new desktop), Wi-Fi, battery, clock |
| `src/glass.rs` | Glass look: capture, blur, tint, rim |
| `src/controls.rs` | Volume, brightness, Bluetooth |
| `src/popover.rs` | Quick-settings panel |
| `src/menu.rs` | The dock's right-click menu (liquid glass) |
| `src/preview.rs` | Dock window previews (live thumbnails) |
| `src/icons.rs` | Speaker, sun, Bluetooth icons |
| `src/dock.rs` | Dock (replaces the taskbar) |
| `src/canvas.rs` | Pixel buffer for layered windows |
| `src/island.rs` | Dynamic island window (layered, topmost, per-pixel alpha) |
| `src/media.rs` | Now-playing info from Windows media controls (background thread) |
| `src/text.rs` | Text drawing (fontdue + Segoe UI) |
| `src/timer.rs` | Timer state and page |
| `src/resources.rs` | Resources page: CPU and memory graphs |
| `src/ai.rs` | AI page: Claude / Codex / Antigravity launcher and usage limits (WinHTTP, `agy`) |
| `src/aipanel.rs` | The settings pop-up (AI / Behavior / Display tabs), opened by the gear at the top left of the AI page |
| `src/settings.rs` | Island options (open on hover or click, size, animation speed, start page, scroll, timer alerts, all displays), saved in `%LOCALAPPDATA%\HalfMac\settings.txt` |
| `src/ui.rs` | Shared drawing helpers and icons |
| `src/spring.rs` | Spring animation used everywhere |
| `src/draw.rs` | Drawing helpers (rounded rect) |

## Roadmap

1. [x] Island: pill, hover expand, spring animation
2. [x] Island content: text + now-playing (Windows media session API)
   - [x] album art, play/pause/skip buttons
   - [x] timers, resources, Claude button + Claude Code usage
3. [x] Top bar: reserves screen space, app name, Wi-Fi, battery, clock
4. [ ] Dock: pinned apps, icons, hover zoom
5. [ ] Dock: running-app tracking, hide the Windows taskbar
6. [ ] Polish: blur/glass, auto-hide, fullscreen detection

## Notes

- The Claude, Codex and Antigravity logos in `assets/ai-*.png` come from the LobeHub icon set (`@lobehub/icons-static-png`, MIT) and belong to Anthropic, OpenAI and Google. They are used here only to mark the launchers in a personal tool.
- To see Claude limits you must be signed in to Claude Code (a terminal login, separate from the Claude chat app): install it with `irm https://claude.ai/install.ps1 | iex` in PowerShell, run `claude`, and sign in. For Codex run `codex login`; for Antigravity run `agy login`.
- All text is Inter (SIL Open Font License, `assets/Inter-LICENSE.txt`). Regular and SemiBold are trimmed to Latin
  characters and embedded in the exe (about 26 KB each), so nothing needs installing. Digits in timers use a
  fixed width so they don't wobble as they tick.
