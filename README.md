<p align="center">
  <img src="assets/hero-banner.png" alt="Antigravity Skydive — Open-source ChatGPT Skydive alternative for Google Antigravity on Windows" width="100%" />
</p>

<p align="center">
  <a href="https://github.com/Denmurzik/agy-skydive/releases/tag/v0.1.0"><img src="https://img.shields.io/badge/release-v0.1.0-3186FF?style=for-the-badge" alt="Release v0.1.0" /></a>
  <img src="https://img.shields.io/badge/Windows-10%20%2F%2011-0078D4?style=for-the-badge&logo=windows11&logoColor=white" alt="Windows 10/11" />
  <img src="https://img.shields.io/badge/Rust-Native%20Win32-FC413D?style=for-the-badge&logo=rust&logoColor=white" alt="Rust" />
  <img src="https://img.shields.io/badge/Google%20Antigravity-Plugin-00B95C?style=for-the-badge" alt="Google Antigravity Plugin" />
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-FFE432?style=for-the-badge" alt="MIT License" /></a>
</p>

<p align="center">
  <strong>🇬🇧 English</strong> &nbsp;|&nbsp; <a href="README.ru.md">🇷🇺 Русский</a>
</p>

---

**Antigravity Skydive** is an open-source **ChatGPT Skydive alternative** built natively in Rust for **Google Antigravity CLI (`/voice live`)** on Windows — with **$0 extra API keys**, **0px cursor hijack**, **offline RU/EN OCR**, **`<15ms` voice reflexes**, and a **60fps voice-reactive Antigravity Cloud HUD**.

Speak naturally to control any Windows app, click opaque canvas/Electron buttons without screenshots, highlight UI elements with click-through visual guides, or fire instant media & navigation reflexes — all inside your existing Google Antigravity session.

---

## Live Motion Showcase

> Rendered directly by `agy-skydive-mcp.exe`'s native Rust GDI/Win32 layered overlay engine (`WDA_EXCLUDEFROMCAPTURE`, `0%` idle CPU).

| Voice-Reactive Antigravity Cloud & Text-Only Pill | Zero-Hijack Rounded AI Cursor & Dual Click Ripple |
| :---: | :---: |
| <img src="assets/cloud-demo.gif" alt="Voice-reactive feathered Antigravity cloud HUD with symmetrical text-only status pill" width="420" /> | <img src="assets/cursor-demo.gif" alt="Softly-rounded blue-cyan AI cursor gliding along curved mist trail with dual click ripples" width="420" /> |
| 7-lobe scalloped volumetric cloud reacts to live voice amplitude with a clean, symmetrical text-only status pill tucked underneath. | Softly-rounded `18×20px` AI pointer glides in a curved mist arc and ripples on click while leaving your physical mouse untouched (`0px` drift). |

### Live Demo Scenario

<p align="center">
  <img src="assets/demo-scenario.gif" alt="End-to-end Windows live demo: focus window, offline OCR click Create Note, type note, cyan guide on Send, click Send with 0px cursor drift" width="760" />
</p>

<p align="center">
  <a href="https://github.com/Denmurzik/agy-skydive/releases/download/v0.1.0/demo.mp4"><strong>Watch full 1280×720 H.264 video (demo.mp4)</strong></a> &nbsp;·&nbsp; Real Win32 recording with <code>SKYDIVE_ALLOW_CAPTURE=1</code>
</p>

> Unedited run: wake cloud HUD → offline OCR click **"Create Note"** → type note → click-through cyan `guide` arrow & circle on **"Send"** → click **"Send"** → emerald confirmation with **`0px` physical mouse drift**.

---

## Why Antigravity Skydive?

| Feature | **Antigravity Skydive** | ChatGPT Skydive | Freefall (Windows) | Cua Driver |
| :--- | :---: | :---: | :---: | :---: |
| **Open-Source & Self-Contained** | **MIT · Native Rust (`~1 MB`)** | Closed / macOS-first | Open-source | Open-source |
| **Extra API Keys / Billing** | **$0 (uses your `agy` session)** | ChatGPT subscription | External LLM API | External VLM API |
| **Native Windows 10/11 UIA + WinRT** | **Yes (`0.7ms` hot UIA)** | No | Partial | Partial / VM-centric |
| **Offline On-Device OCR (RU/EN)** | **`6.6–25.5ms` (`Windows.Media.Ocr`)** | Cloud vision | Cloud vision | Cloud vision |
| **Zero Cursor Hijack (`GetCursorPos`)** | **`0px` drift (`SendInput + PT_PEN`)** | Takes over cursor | Moves physical cursor | Moves VM cursor |
| **Instant Local Voice Reflexes** | **`<15ms` via Named Pipe** | Cloud roundtrip | Cloud roundtrip | Cloud roundtrip |
| **True Background UIA Inspection** | **Yes (no focus steal)** | Foreground only | Foreground only | Foreground only |
| **60fps Voice HUD & Click-Through Guides** | **Yes (`WDA_EXCLUDEFROMCAPTURE`)** | macOS overlay | No | No |
| **Continuous Live Video Stream** | Audio-only (`/voice live`)* | Continuous video | Screenshots | Screenshots |

> **\*Honest architectural tradeoff:** Google Antigravity's `/voice live` is full-duplex **audio-only** rather than continuous video streaming. Antigravity Skydive compensates cleanly at the OS level:
> 1. **`0.7ms` Hot UIA Cache** + **`skydive_context.txt`** automatically injects the live window and clickable `#id` elements before Turn 1 starts (zero wasted `see()` turn).
> 2. **`<15ms` Fast Reflexes** execute media, volume, scroll, app launches, and safe clicks over `\\.\pipe\agy-skydive-fast` with zero LLM tool roundtrip.
> 3. **`6.6–25.5ms` Offline `Windows.Media.Ocr`** resolves text on opaque/canvas apps (`Spotify`, `Ghostty`, Electron, Qt) without capturing or uploading screenshots.
> 4. **True background UIA** & **`$0` extra API cost** keep sessions fast, private, and completely inside Antigravity.

---

## Measured Windows 11 Benchmarks

All numbers measured on a real Windows 11 desktop against the release binaries:

| Subsystem / Operation | Measured Result | Notes |
| :--- | ---: | :--- |
| `see(mode="ui")` — Hot UIA Cache | **`0.7 ms`** | Cached foreground tree with `#id` refs |
| `find(query)` — UIA + OCR Fallback | **`19 ms`** | Auto-falls back to offline OCR if UIA returns 0 matches |
| `Windows.Media.Ocr` (Offline RU/EN) | **`6.6 – 25.5 ms`** | On-device WinRT OCR; powers `click_text` without screenshots |
| 3-Zone ROI Closed-Loop Verify | **`0.55 ms`** | Emits `[confirmed]`, `[no_effect]`, `[occluded]`, `[uipi_blocked]` |
| Named Pipe Ping (`\\.\pipe\agy-skydive-fast`) | **`0.2 ms`** | `OwnerOnly` SID DACL, local-only single-instance pipe |
| Fast Voice Reflexes (End-to-End) | **`< 15 ms`** | `agy-skydive-hook.exe` (`<5ms`) → named pipe → Win32 input |
| Physical Mouse Drift (`GetCursorPos`) | **`0 px`** | Origin refreshed before every atomic `SendInput + PT_PEN` step |
| Release Binary Size (`agy-skydive-mcp.exe`) | **`~1 MB`** | Single zero-dependency Rust executable (`opt-level="s"`, LTO) |
| Idle Overlay HUD CPU Usage | **`0% CPU`** | Sleep-on-idle Win32 layered window; wakes at 60fps on activity |

---

## Installation

### 1-Line PowerShell Install (Recommended)

Downloads the signed-hash release binaries (`agy-skydive-mcp.exe`, `agy-skydive-hook.exe`, verified via `SHA256SUMS.txt`) and installs the Antigravity plugin + `skydive` agent profile into `~/.gemini/config/`:

```powershell
irm https://raw.githubusercontent.com/Denmurzik/agy-skydive/main/install.ps1 | iex
```

### Build from Source

Requires [Rust](https://rustup.rs/) (`cargo`) on Windows 10/11 (x64):

```powershell
git clone https://github.com/Denmurzik/agy-skydive.git
cd agy-skydive
.\install.ps1 -FromSource
```

Or compile manually:

```powershell
cargo build --release
.\install.ps1 -LocalBinDir .\target\release
```

---

## Quick Start

1. Launch Google Antigravity CLI with the installed `skydive` agent profile:

```powershell
agy --agent skydive --model gemini-helium-low --effort none
```

2. Press **`F6`** (or type `/voice live`) to start full-duplex live voice mode.
3. Start speaking — the Antigravity Cloud HUD appears automatically as actions run, and your mouse stays completely free.

---

## Voice Examples

| What You Say | What Happens Under the Hood | Typical Latency |
| :--- | :--- | :---: |
| *"Pause the music"* / *"Поставь на паузу"* | PreInvocation hook fires `quick(play_pause)` over `\\.\pipe\agy-skydive-fast` → `[REFLEX_DONE]` | **`<15 ms`** |
| *"Turn volume up"* / *"Сделай погромче"* | Direct media/volume reflex via named pipe, zero LLM tool call | **`<15 ms`** |
| *"Open Spotify"* / *"Открой Telegram"* | Allowlisted `launch_app` reflex focuses or launches the app immediately | **`<15 ms`** |
| *"Click the Settings button"* | Uses `[SKYDIVE_LIVE_CONTEXT]` `#id` ref in 1-shot `act` — skips `see()` | **1 turn** |
| *"Click 'Liked Songs' in Spotify"* | Runs offline `Windows.Media.Ocr` via `act(click_text)` — no screenshot needed | **`~24 ms` OCR** |
| *"Show me where the Export button is"* | Draws click-through `guide` arrow/circle/badge without clicking anything | **Instant HUD** |
| *"Click Send"* / *"Нажми удалить"* | **Blocked by destructive denylist** from instant reflexes — safely handled by the model | **Guarded** |

---

## Tools & Capabilities

`agy-skydive-mcp.exe` exposes **6 eager MCP tools** tailored for low-latency desktop automation:

| Tool | Purpose | Highlights |
| :--- | :--- | :--- |
| **`see`** | Inspect windows, UIA tree (`#id` refs), and optional Set-of-Mark JPEG screenshots | Modes: `ui` (`0.7ms` hot), `both`, `screen`, `windows`; automatic password masking |
| **`find`** | Locate controls by name, `automation_id`, value, or role | Stores clickable `#id` refs immediately; auto-falls back to offline RU/EN OCR |
| **`act`** | Execute batched GUI steps with closed-loop verification & fallback | `focus`, `open`, `launch_or_focus`, `click`, `click_text`, `hover`, `move`, `drag`, `mouse_down`/`up`, `type`, `key`, `key_down`/`up`, `scroll` (`bg` / pixel), `wait_ui`, `wait_window`, `wait_idle`; emits `[confirmed]`, `[no_effect]`, `[occluded]`, `[uipi_blocked]`, `[stale_ref]` |
| **`guide`** | Draw click-through visual overlay annotations without modifying UI | `arrow`, `circle`, `box`, `badge` with TTL & custom colors; excluded from captures |
| **`quick`** | Fire zero-focus instant reflexes (`<5ms`) | `play_pause`, `next_track`, `prev_track`, `vol_up`, `vol_down`, `mute`, `fullscreen`, `minimize`, `scroll_down`, `scroll_up`, `back` |
| **`clipboard`** | Read or write Unicode text on the Windows clipboard | `get` / `set` with full UTF-16 support |

---

## Architecture

<p align="center">
  <img src="assets/architecture.png" alt="Antigravity Skydive Architecture Diagram" width="100%" />
</p>

1. **Voice Live (`F6` / Full-Duplex):** Google Antigravity CLI streams live speech and passes conversation context to the `PreInvocation` hook.
2. **PreInvocation Hook (`agy-skydive-hook.exe`, `<5ms`):** Strictly activates only on real live voice turns (paired `<talker_agent_context>` tags — **zero interference with normal coding chats**).
   - **Fast Reflex Branch (`<15ms`):** Safe media, volume, scroll, allowlisted app launches, and verified non-destructive clicks execute directly over `\\.\pipe\agy-skydive-fast` and return `[REFLEX_DONE]`.
   - **Zero-Turn Context Branch (`~4ms`):** Reads `skydive_context.txt` and injects `[SKYDIVE_LIVE_CONTEXT]` (active window + hot `#id` UIA elements & coordinates) so the model acts in 1 shot without calling `see(mode="ui")`.
3. **Native Rust MCP Server (`agy-skydive-mcp.exe`, `~1 MB`):** Unifies the `0.7ms` UIA hot cache, `6.6–25.5ms` offline WinRT OCR, `0.55ms` 3-zone ROI verification, atomic `SendInput + PT_PEN` (`0px` drift), and the 60fps voice-reactive Antigravity Cloud + rounded AI cursor HUD.

---

## Safety & Privacy

- **`Esc×2` Instant Emergency Stop:** Double-pressing `Esc` is the dedicated hardware kill-switch — it immediately aborts any running `act` sequence, flashes the coral abort feedback on the cloud HUD, and releases all held modifier keys. Normal mouse movement never triggers false aborts.
- **Destructive Reflex Denylist (RU + EN):** Imperative and infinitive destructive verbs (`delete`, `send`, `close`, `pay`, `buy`, `transfer`, `confirm`, `submit`, `erase`, `wipe`, `shutdown`, `reboot`, `удал`, `отправ`, `закр`, `оплат`, `перевод`, `подтверд`, etc.) are strictly excluded from `<15ms` instant reflexes and routed through the model.
- **Hardened Local Named Pipe (`OwnerOnly` DACL):** `\\.\pipe\agy-skydive-fast` enforces a current-user-SID-only Windows Security Descriptor (`OwnerOnly`), `PIPE_REJECT_REMOTE_CLIENTS`, and `FILE_FLAG_FIRST_PIPE_INSTANCE` (`nMaxInstances = 1`), with an explicit allowlist of safe pipe operations (no raw arbitrary execution).
- **Zero Coding-Chat Pollution:** `agy-skydive-hook.exe` stays 100% dormant during ordinary text and coding chats, returning an empty no-op payload unless a real live voice turn is detected.
- **Automatic Password Masking:** Password fields (`IsPassword`) are automatically redacted in UIA snapshots and `skydive_context.txt`.
- **Capture-Invisible HUD (`WDA_EXCLUDEFROMCAPTURE`):** All Skydive overlays (cloud, pill, AI cursor, guides) are excluded from screenshots, OCR captures, and screen shares.

---

## Uninstall

Run the uninstaller script to cleanly stop `agy-skydive-mcp.exe` and remove the plugin and `skydive` agent profile:

```powershell
irm https://raw.githubusercontent.com/Denmurzik/agy-skydive/main/uninstall.ps1 | iex
```

Or locally from a cloned repo:

```powershell
.\uninstall.ps1
```

---

## License

Released under the [MIT License](LICENSE).
