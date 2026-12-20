---
name: skydive
description: Run fast voice-live Windows desktop automation sessions using the `skydive` MCP server (`see`, `find`, `act`, `guide`, `quick`, `clipboard`) with <15ms reflexes, offline RU/EN OCR, and zero-cursor-hijack pointer control.
---

# Antigravity Skydive

Use this skill for real-time Windows GUI control, visual overlay guidance, and low-latency voice desktop commands via the `skydive` MCP server.

## Fast Voice Launch

```powershell
agy --agent skydive --model gemini-4-hydrogen-low --effort none --settings '{"verbosity":"low"}'
```

## Tool Selection

| Tool | Use when | Notes |
| --- | --- | --- |
| `quick` | Instant media, volume, window, scroll, or back actions | `<5ms`, no focus needed, `see_after: "none"` |
| `act` | Multi-step GUI sequences, clicks, typing, hotkeys, drag, URI `open`, `click_text` | Always pass a 2–4 word `summary` for the HUD pill; default `see_after: "ui_delta"` |
| `find` | Locate a specific element by name/role | Auto-falls back to offline RU/EN OCR when UIA finds 0 matches |
| `see` | Inspect active window UI tree (`mode="ui"`) or screen (`mode="screen"`) | Skip on Turn 1 when `[SKYDIVE_LIVE_CONTEXT]` is already injected |
| `guide` | Point out elements visually (`arrow`, `circle`, `box`, `badge`) | Use for "show me where/how" requests without clicking |
| `clipboard` | Read or write the Windows clipboard directly | Faster and safer than `ctrl+a`/`ctrl+c`/`ctrl+v` for long text |

## Workflow

1. If a system message contains `[REFLEX_DONE: ...]`, skip all tools and immediately confirm in 1–2 words.
2. If `[SKYDIVE_LIVE_CONTEXT]` is injected at turn start, execute a single batched `act` call directly from its coordinates and element refs.
3. On `opaque_uia` or canvas apps (`Spotify.exe`, `ghostty.exe`, custom Qt/CEF), prefer `act` `click_text` (~24ms offline `Windows.Media.Ocr`) over screenshots.
4. When spatial layout genuinely needs vision, read `~/.gemini/antigravity-cli/skydive_live.jpg` with `read_file` **in parallel** with `see(mode="ui")` (use an absolute path if the host tool requires it).
5. Check every `act` receipt before claiming success:
   - `[confirmed ...]`, `[popup_opened ...]`, `[window_changed]`: proceed or reply in 1 short sentence.
   - `[no_effect ...]`: retry via fallback or `click_text`.
   - `[uipi_blocked]` / `[secure_desktop]`: report the UAC/elevation boundary to the user.
   - `[occluded: ...]`, `[stale_ref]`, `[ref_shifted ...]`: re-ground before retrying.

## Safety

- **`Esc×2`** is the sole emergency stop — aborts any active `act` sequence and releases held modifiers.
- Ask brief confirmation before destructive close shortcuts (`ctrl+shift+w`, `alt+f4`) when the transcript is ambiguous or the target title is unknown.
- Verify browser `find` targets lie inside `[Document]` on `partial` snapshots before clicking or guiding.
