<p align="center">
  <img src="logo/PNG/hal_ecg_128.png" alt="nextm logo" width="128" height="128" />
</p>

<h1 align="center">nextm</h1>

<p align="center">
  <strong>Lightweight System Monitor, Task Manager, Network &amp; Service Inspector, ClickPaste &amp; Diagnostics Suite for Windows 11</strong><br />
  <em>Crafted with precision by <strong>Lorenzo Pompili</strong></em>
</p>

<p align="center">
  <a href="https://github.com/lorenzopompili/nextm/releases/latest"><img src="https://img.shields.io/badge/Release-v0.2.0-0078D4.svg" alt="Release v0.2.0" /></a>
  <img src="https://img.shields.io/badge/Language-Rust%201.100%20%7C%20Edition%202024-orange.svg" alt="Rust 2024" />
  <img src="https://img.shields.io/badge/Platform-Windows%2011%20(x64%20%7C%20ARM64)-0078D4.svg" alt="Windows 11" />
  <img src="https://img.shields.io/badge/GUI-Pure%20Win32%20GDI-success.svg" alt="Pure Win32 GDI" />
  <img src="https://img.shields.io/badge/Runtime%20DLLs-0%20External-brightgreen.svg" alt="Zero External DLLs" />
  <img src="https://img.shields.io/badge/License-MIT%20%2F%20Apache--2.0-lightgrey.svg" alt="License" />
</p>

---

## 💡 Why nextm was created

> *"I needed a monitor and task manager that was instant to open and use, consumed negligible system resources, and brought together everything I need on a daily basis in a single place: unobtrusive system tray monitoring, deep process inspection, Windows service control, live network diagnostics, and practical tools like ClickPaste."*  
> — **Lorenzo Pompili**, creator of nextm

On modern Windows, diagnostic utilities are often bloated, fragmented, or require heavy runtimes and kernel drivers. **nextm v0.2.0** packs everything into a single **~1.6 MB** self-contained native binary:
1. **Instant & Light:** Launches in under 100 ms, built in pure Rust + double-buffered Win32 GDI (no .NET, WebView2, Electron, or VC++ Redistributable).
2. **All-in-One Single-Window UX:** Organized around a collapsible **hamburger sidebar** with expandable accordions, inline panels (zero popup clutter), `? Info` help banners on every view, and native floating tooltips explaining every control.
3. **Zero Kernel Drivers & Strict Hardening:** Only **15 native Windows/UCRT static DLL imports** (verified by `xtask check-imports`, empty delay-load table, `DependentLoadFlags: 0x0800`); optional system DLLs (`dwmapi.dll`, `iphlpapi.dll`, `winhttp.dll`, `wlanapi.dll`, `powrprof.dll`, `shcore.dll`, `uxtheme.dll`) are loaded strictly from `System32` on demand.
4. **Native Bilingual UI (English & Italian):** Automatically detects the Windows display language (`Auto (OS)`: Italian on Italian Windows, English on all other languages) with instant live switching in **Settings**.

---

## ✨ What's in v0.2.0

### 1. System Tray Monitoring & Rich Hover Popup
- **Modular Tray Icons:** Independently toggle CPU %, RAM %, GPU %, Network rate, ACPI/CPU temp, GPU temp, Disk temp, and a dedicated **ClickPaste** tray icon.
- **Customizable Icon Style:** Numbers-only crisp pixel-art digits or icon + digits, light/dark taskbar adaptation, High Contrast support, amber/red thresholds with hysteresis, EcoQoS, display-off pause, and battery saver slowdown.
- **Flicker-Free Per-Monitor DPI Hover Card:** Adapts cleanly across mixed-DPI multi-monitor setups, clamps to the monitor work area, and supports optional toggles for **top CPU/RAM/Network processes**, **per-core loads**, **disk I/O & space**, **30s sparklines**, **GPU/VRAM**, **local Wi-Fi & ping** (no HTTP), **Mic/Cam privacy indicator**, **NVMe SMART**, and **system health counts**.
- **1:1 Right-Click Tray Menu:** Mirrors the entire sidebar hierarchy plus **Quick actions** (`Window → Details Crosshair`, `Window → Connections Crosshair`, `ClickPaste tray icon`, `Keep Awake`, `Flush DNS`, `Copy local IP`). Guarded so the hover popup never overlaps an open context menu.

---

### 2. Unified Single-Window Sidebar (KISS Layout)

```text
≡ nextm
  P Processes
  R Network ▾          Connections  |  Live Feed  |  Interfaces & IP
  S System  ▾          Services  |  Startup  |  Disks & SMART  |  Privacy (Mic/Cam)  |  Events & Crashes
  T Tools   ▾          ClickPaste  |  Keep Awake  |  Quick actions  |  Diagnostics
  ───────────────────────────────────
  * Settings
  / Search all         (Ctrl+K inline — includes Lock Finder)
  i About
```

#### Processes & 7-Tab Process Details
- **Grouped Tree & Flat Views:** Expand/collapse by executable name, real-time filtering (`orphan`, `handle`, `gdi`, `leak`), sorting, **Quick Kill** banner for hung windows (`IsHungAppWindow`), **Memory Leak Hunter**, and **`Target` (Window → PID)** crosshair.
- **Dedicated 7-Tab Process Detail Inspector** (native Windows 11 title bar & standard close button):
  1. **Overview:** 3-card summary, command line, CWD, VRAM, priority class, CPU core affinity, EcoQoS toggle, suspend/resume/kill process or full process tree.
  2. **PE:** Pure-Rust PE parser showing ASLR/DEP/CFG mitigations, imports, and missing DLLs.
  3. **Environment:** Process environment variables from PEB.
  4. **Threads:** Thread list with NT `KWAIT_REASON`.
  5. **Modules:** Loaded DLLs.
  6. **Handles:** Asynchronous kernel handle scan (anti-deadlock).
  7. **Services & Sockets:** Explodes `svchost.exe` into its hosted Windows services (Start/Stop), lists **direct PID TCP/UDP sockets** with one-click **Close** (IPv4 TCP), AND walks the **descendant process tree** (`WindowsTerminal.exe → pwsh.exe → claude.exe / node.exe`) to display **child process connections** with PID-reuse protection.

#### Network (`Connections`, `Live Feed`, `Interfaces & IP`)
- **Connections:** Extended TCP/UDP tables (IPv4/IPv6) with process correlation, `[LAN]`/`[WAN]`/`[Loopback]`/`[CGNAT]` badges, one-click WHOIS (`ipinfo.io`), TCP close, and **`Target` crosshair** that jumps directly to **Process Details → Services & Sockets**.
- **Live Feed:** Real-time stream of newly opened (`+`) and closed (`-`) TCP/UDP connections with Pause/Resume, Clear, **Copy feed**, and draggable scrollbar.
- **Interfaces & IP:** 3 KPI summary cards (**Public IP** via `winhttp.dll` on demand only, **Default Gateway + ICMP ping**, **Active DNS + ICMP ping**), separate sections for **Physical adapters** and **Virtual / VPN / Tunnel adapters** (avoiding misleading `100000 Mbps` labels by showing `virtual (nominal)` and clean `Gbps`/`Mbps` formatting), plus `DHCP/Static`, `MTU`, `MAC`, Wi-Fi SSID/signal/TX/RX, and **Copy summary**.

#### System Monitoring (`Services`, `Startup`, `Disks & SMART`, `Privacy`, `Events & Crashes`)
- **Services:** SCM service browser linked to host PIDs with Start/Stop.
- **Startup:** Scans `HKCU\Run`, `HKLM\Run` (64/32-bit), Startup folders (`.lnk` parser), and Store/MSIX apps with Task Manager–compatible `StartupApproved` enable/disable.
- **Disks & SMART:** Mounted volume space and NVMe S.M.A.R.T. health (`CreateFileW`, remaining life %, temperature, media errors; requires Admin for NVMe logs).
- **Privacy (Mic/Cam):** Read-only real-time check of apps accessing microphone or webcam via Windows ConsentStore.
- **Events & Crashes:** Recent application crashes, hangs, Kernel-Power 41, Disk, and WHEA events with one-click **Copy report**.

#### Tools (`ClickPaste`, `Keep Awake`, `Quick actions`, `Diagnostics`)
- **ClickPaste:** Types clipboard text as real keystrokes where `Ctrl+V` is blocked — dedicated tray icon, compact `220×220` Z-order-walk crosshair (zero Windows 11 notification bell flicker), **manual editable fields** (`ms/char`, start delay, max chars), newline modes (`Enter`, `Shift+Enter`, `Tab`, `None`), trim trailing newline, VM/RDP Virtual-Key fallback, clear clipboard after typing, and instant **`Win+Esc` / `Esc` abort**.
- **Keep Awake (Caffeine):** Editable duration in minutes (`0` = always on) via Windows Power API.
- **Quick actions:** Window→PID crosshair, Flush DNS, Copy local IPv4.
- **Diagnostics:** **Spike Snapshot** (CPU/RAM/I/O offenders), **Flash Procs** (captures short-lived processes every 200 ms), and **Installer Diff** (compare startup, services & ports before/after installing software).

#### Inline `Search all` (`Ctrl+K`) — Includes Lock Finder
- Built directly into the sidebar right below **Settings** (zero popup window, zero duplicate buttons in top bars).
- Searches simultaneously across **Processes (`PROC`)**, **TCP/UDP Ports (`PORT`, exact `:8080` match)**, **Locked Files (`LOCK`, type a path like `C:\path\file`)**, **Network/IP/DNS/MAC/SSID (`NET`)**, **Services (`SVC`)**, **Startup (`AUTO`)**, **Disks (`DISK`)**, **Privacy (`PRIV`)**, **Crashes (`EVNT`)**, and **Views/Tools (`VIEW`)** with full keyboard navigation (`↑↓` + `Enter`).

#### Settings & About
- 3 clean cards: **Tray Icons & Power**, **Hover Popup & Metrics**, **System, Language & Alerts** (`Auto (OS)` showing detected `(Auto: IT)` / `(Auto: EN)`, manual `Italiano` / `English`, autostart user & Admin Task, CPU/RAM/Disk alerts, Blackbox CSV recorder, update check).

---

## 🚀 Installation & Downloads

Download the latest release from [GitHub Releases](https://github.com/lorenzopompili/nextm/releases/tag/v0.2.0):

### Option A: Windows Installer (Recommended)
Download `nextm-setup-v0.2.0.exe`:
- **Bilingual Setup:** English and Italiano.
- **No UAC Required:** Installs to `%LOCALAPPDATA%\Programs\nextm` by default (or `Program Files` when elevated).
- **Clean Uninstaller:** Removes process, scheduled tasks, files, and `HKCU\Software\nextm` registry keys.

### Option B: Standalone / Portable Edition
Download `nextm-v0.2.0-windows-x64.exe` / `nextm-v0.2.0-windows-arm64.exe` or the portable `.zip`:
- Place an empty **`nextm.ini`** next to `nextm.exe` to enable **Pure Portable Mode** (all settings stored locally, zero Registry writes).

### Verify SHA-256 Checksums
Check against `SHA256SUMS.txt` included in every release.

---

## 🎮 Quick Controls & Shortcuts

| Action / Shortcut | Effect |
|---|---|
| **Left Click / Double Click** (tray icon) | Toggles the main inspection window |
| **Mouse Hover** (tray icon) | Shows the floating telemetry summary card |
| **Right Click** (tray icon) | Opens the full 1:1 context menu (hover suppressed) |
| **`Ctrl+K`** (in main window) | Jumps straight to inline **Search all** |
| **`Win+Esc` / `Esc`** (ClickPaste) | Immediately stops typing or cancels crosshair |
| **`F5`** | Refreshes active view / process detail |
| **`Space` / Arrows / `Del`** | Expand/collapse groups, navigate, toggle startup, terminate process |

---

## 🛠️ Building from Source

Toolchain is pinned via `rust-toolchain.toml` (**Rust 1.100.1**, Edition 2024, `windows-sys 0.101`, `windows-link 0.101`).

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release -p nextm
cargo run -p xtask -- check-imports target/release/nextm.exe
cargo run -p xtask -- check-size target/release/nextm.exe --budget size-budget-x86_64-pc-windows-msvc.txt
cargo run -p xtask -- dist
```

---

## 👤 Author

**Lorenzo Pompili**  
- Email: [lorenzo.pompil@gmail.com](mailto:lorenzo.pompil@gmail.com)  
- Primary dev repo: [nextm on GitLab](https://gitlab.com/p3678/nextm)  
- Public releases: [nextm on GitHub](https://github.com/lorenzopompili/nextm)

## 📄 License

Dual-licensed under [MIT License](LICENSE-MIT) or [Apache License 2.0](LICENSE-APACHE).
