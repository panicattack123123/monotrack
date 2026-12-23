# monotrack

Minimalist monochrome screen-time & activity tracker for Windows 11 — smart media AFK bypass, hourly timeline, categories, CSV export, and built-in 1-click SHA-256 auto-updates.

[![Download](https://img.shields.io/badge/Download-Latest_.exe-FAFAFA?style=flat-square&labelColor=09090B)](https://github.com/panicattack123123/monotrack/releases/latest)
[![monohub](https://img.shields.io/badge/Install_via-monohub-18181B?style=flat-square&labelColor=09090B)](https://github.com/panicattack123123/monohub/releases/latest)
[![Platform](https://img.shields.io/badge/Platform-Windows_11-18181B?style=flat-square&labelColor=09090B)](https://panicattack123123.github.io/mono/)
[![License](https://img.shields.io/badge/License-MIT-18181B?style=flat-square&labelColor=09090B)](LICENSE)

![monotrack screenshot](assets/screenshot.png)

## Features

- **Automatic Activity & Browser Tracking**: 1-second foreground window tracking with friendly app names, browser website/sub-activity detection, 6 monochrome categories (`Games`, `Dev`, `Browser`, `Social`, `Media`, `System`), custom category overrides, and an ignored system-process list.
- **Smart AFK Detection with Media Bypass**: Configurable idle timeout (default 5 min) using WASAPI audio detection and media-app heuristics so watching videos or streams isn't dropped as AFK.
- **Analytics Views**:
  - **Today**: Day navigation, live status (`Active`, `Watching Media`, `AFK`, `Paused`), 24-hour activity timeline, optional daily goal, streak counter, longest session, and first/last active timestamps.
  - **Apps**: Aggregated usage across Today, 7 days, 30 days, and All time with search, category filters, 7-day sparklines, and expandable sub-activities.
  - **Week & Activity**: Multi-day summaries and activity history.
- **Offline-First & CSV Export**: Atomic local JSON persistence and one-click CSV export.
- **Native Tray App**: Borderless monochrome glass UI (`eframe`/`egui` + DWM styling), bilingual English/Russian UI (live switcher + tray menu), single-instance guard, pause/resume toggle, `--minimized` launch flag, and Windows autostart toggle.

## Download

Grab the portable single-file executable for Windows 10/11 from [Releases](https://github.com/panicattack123123/monotrack/releases/latest).

## Build from Source

Requires Rust (`x86_64-pc-windows-gnu` recommended so `windres` embeds the Windows icon resource via `build.rs`; if `windres` is absent, the build still succeeds without the embedded `.ico`).

```powershell
cargo build --release
```

The compiled binary will be at `target/release/monotrack.exe`.

## Data Storage & Privacy

100% local with zero telemetry. Activity logs and settings are stored under:

- `%LOCALAPPDATA%\monotrack\data.json`

## Notes

- Designed for Windows 10/11.
- Supports English and Russian UI (auto-detected from Windows language on first launch, with instant switching in Settings).

## mono suite

Part of a minimalist monochrome Windows utility suite:

- **[monobar](https://github.com/panicattack123123/monobar)** — Quick-bar for clipboard history, inline calculator, notes, and timers
- **[monomix](https://github.com/panicattack123123/monomix)** — Per-app audio mixer, `Alt+Wheel` volume control, native OSD, and voice ducking
- **[monotrack](https://github.com/panicattack123123/monotrack)** — Screen-time & activity tracker with smart media AFK bypass
- **[monoled](https://github.com/panicattack123123/monoled)** — Bluetooth LE LED strip controller with Ambilight & WASAPI Music Sync
- **[monovpn](https://github.com/panicattack123123/monovpn)** — Minimalist sing-box VPN client (VLESS/Reality, TUN & System Proxy)

## License

[MIT](LICENSE)

---

<sub>Made with love & Antigravity.</sub>
