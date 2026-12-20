#![recursion_limit = "256"]

mod capture;
mod executor;
mod fast_pipe;
mod input;
mod ocr;
mod overlay;
mod safety;
mod state;
mod uia;
mod verify;
mod voice_meter;

use executor::Executor;
use overlay::OverlayHandle;
use serde_json::{json, Value};
use state::AppState;
use std::io::{self, BufRead, BufWriter, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use uia::UiaClient;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

fn send_json(writer: &Arc<Mutex<BufWriter<io::Stdout>>>, val: &Value) {
    if let Ok(mut w) = writer.lock() {
        if let Ok(line) = serde_json::to_string(val) {
            let _ = w.write_all(line.as_bytes());
            let _ = w.write_all(b"\n");
            let _ = w.flush();
        }
    }
}

fn ok_response(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    })
}

fn err_response(id: Value, code: i64, msg: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": msg
        }
    })
}

fn tools_schema() -> Value {
    let ro_annotations = json!({
        "readOnlyHint": true,
        "destructiveHint": false,
        "idempotentHint": true
    });
    let act_annotations = json!({
        "readOnlyHint": false,
        "destructiveHint": true,
        "idempotentHint": false,
        "openWorldHint": true
    });
    let clipboard_annotations = json!({
        "readOnlyHint": false,
        "destructiveHint": true,
        "idempotentHint": false
    });

    let see_tool = json!({
        "name": "see",
        "description": "Inspect the Windows desktop: list windows, read UI Automation tree with #id refs, and/or capture a downscaled JPEG screenshot with optional Set-of-Mark annotations and grid.",
        "annotations": ro_annotations,
        "inputSchema": {
            "type": "object",
            "properties": {
                "mode": { "type": "string", "enum": ["both", "ui", "screen", "windows"], "default": "both" },
                "window": { "type": "string", "description": "Optional window exe/title substring (defaults to foreground)." },
                "max_width": { "type": "integer", "minimum": 320, "maximum": 3840, "default": 1024 },
                "quality": { "type": "integer", "minimum": 35, "maximum": 95, "default": 62 },
                "region": { "type": "array", "items": { "type": "integer" }, "minItems": 4, "maxItems": 4, "description": "[x, y, w, h] screen region." },
                "annotate_ui": { "type": "boolean", "description": "Default true in 'both' mode, false in 'screen' mode." },
                "grid": { "type": "boolean", "default": false }
            }
        }
    });

    let find_tool = json!({
        "name": "find",
        "description": "Take a fresh UIA snapshot (stored so returned #id refs are immediately clickable via act) and filter elements by name, automation_id, or value.",
        "annotations": ro_annotations,
        "inputSchema": {
            "type": "object",
            "properties": {
                "query": { "type": "string", "description": "Case-insensitive substring match against name, automation_id, or value." },
                "role": { "type": "string", "description": "Optional case-insensitive role substring." },
                "window": { "type": "string", "description": "Optional window exe/title substring." }
            },
            "required": ["query"]
        }
    });

    let act_tool = json!({
        "name": "act",
        "description": "Execute a sequence of desktop GUI actions (focus, open, launch_or_focus, click, click_text, hover, move, mouse_down, mouse_up, drag, type, key, key_down, key_up, scroll, wait, wait_ui, wait_window, wait_idle) with zero-cursor-hijack execution, closed-loop verification, pre-flight UIPI/occlusion guards, optional per-step fallback, Aurora Island live overlay feedback, and instant double-Esc emergency stop.",
        "annotations": act_annotations,
        "inputSchema": {
            "type": "object",
            "properties": {
                "steps": {
                    "type": "array",
                    "minItems": 1,
                    "items": {
                        "type": "object",
                        "properties": {
                            "op": { "type": "string", "enum": ["focus", "open", "launch_or_focus", "click", "click_text", "hover", "move", "mouse_down", "mouse_up", "drag", "type", "key", "key_down", "key_up", "scroll", "wait", "wait_ui", "wait_window", "wait_idle"] },
                            "window": { "type": "string" },
                            "target": { "type": "string" },
                            "ref": { "type": "integer" },
                            "from_ref": { "type": "integer" },
                            "to_ref": { "type": "integer" },
                            "name": { "type": "string" },
                            "role": { "type": "string" },
                            "x": { "type": "integer" },
                            "y": { "type": "integer" },
                            "button": { "type": "string", "enum": ["left", "right", "middle", "x1", "back", "x2", "forward"] },
                            "modifiers": { "type": "array", "items": { "type": "string", "enum": ["ctrl", "shift", "alt", "win"] } },
                            "count": { "type": "integer", "minimum": 1, "maximum": 3 },
                            "occurrence": { "type": "integer", "minimum": 1, "description": "1-based match index for click_text (default 1)." },
                            "bg": { "type": "boolean" },
                            "from": { "type": "array", "items": { "type": "integer" }, "minItems": 2, "maxItems": 2 },
                            "to": { "type": "array", "items": { "type": "integer" }, "minItems": 2, "maxItems": 2 },
                            "dwell_ms": { "type": "integer", "minimum": 0, "maximum": 5000 },
                            "duration_ms": { "type": "integer", "minimum": 40, "maximum": 5000 },
                            "hold_ms": { "type": "integer", "minimum": 0, "maximum": 5000 },
                            "repeat": { "type": "integer", "minimum": 1, "maximum": 50 },
                            "text": { "type": "string", "description": "Text to type or click (for click_text)." },
                            "clear": { "type": "boolean" },
                            "enter": { "type": "boolean" },
                            "keys": { "type": "string" },
                            "dx": { "type": "integer" },
                            "dy": { "type": "integer" },
                            "pixel_dx": { "type": "integer" },
                            "pixel_dy": { "type": "integer" },
                            "ms": { "type": "integer", "minimum": 0, "maximum": 10000 },
                            "quiet_ms": { "type": "integer", "minimum": 10, "maximum": 2000, "default": 80 },
                            "timeout_ms": { "type": "integer", "minimum": 100, "maximum": 30000 },
                            "fallback": { "type": "object", "description": "Optional fallback step object executed immediately if this step fails." }
                        },
                        "required": ["op"]
                    }
                },
                "visual": { "type": "boolean", "default": true },
                "pace_ms": { "type": "integer", "minimum": 0, "maximum": 1000, "default": 8 },
                "see_after": { "type": "string", "enum": ["ui_delta", "ui", "both", "none"], "default": "ui_delta" },
                "summary": { "type": "string", "description": "Optional short 2-4 word Russian human task caption for the HUD pill (e.g. \"Открываю Spotify\"). Held steady for the entire act call." }
            },
            "required": ["steps"]
        }
    });

    let quick_annotations = json!({
        "readOnlyHint": false,
        "destructiveHint": false,
        "idempotentHint": false,
        "openWorldHint": false
    });
    let quick_tool = json!({
        "name": "quick",
        "description": "Execute an instant media, volume, window, scroll, or navigation reflex (<5ms, no UIA walk, no screenshot) with brief Aurora Island toast feedback.",
        "annotations": quick_annotations,
        "inputSchema": {
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": [
                        "play_pause", "next_track", "prev_track",
                        "vol_up", "vol_down", "mute",
                        "fullscreen", "minimize",
                        "scroll_down", "scroll_up", "back"
                    ]
                }
            },
            "required": ["action"]
        }
    });

    let guide_tool = json!({
        "name": "guide",
        "description": "Show or clear click-through visual overlay annotations (arrow, circle, box, badge) excluded from screen captures.",
        "annotations": ro_annotations,
        "inputSchema": {
            "type": "object",
            "properties": {
                "clear": { "type": "boolean" },
                "ttl_ms": { "type": "integer", "minimum": 0, "default": 6000 },
                "summary": { "type": "string", "description": "Optional short 2-4 word Russian human task caption for the HUD pill (e.g. \"Показываю кнопку\")." },
                "items": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "kind": { "type": "string", "enum": ["arrow", "circle", "box", "badge"] },
                            "from": { "type": "array", "items": { "type": "integer" }, "minItems": 2, "maxItems": 2 },
                            "to": { "type": "array", "items": { "type": "integer" }, "minItems": 2, "maxItems": 2 },
                            "to_ref": { "type": "integer" },
                            "ref": { "type": "integer" },
                            "x": { "type": "integer" },
                            "y": { "type": "integer" },
                            "w": { "type": "integer" },
                            "h": { "type": "integer" },
                            "r": { "type": "integer" },
                            "label": { "type": "string" },
                            "text": { "type": "string" },
                            "color": { "type": "string", "default": "#00E5FF" }
                        },
                        "required": ["kind"]
                    }
                }
            }
        }
    });

    let clipboard_tool = json!({
        "name": "clipboard",
        "description": "Read or write Unicode text on the Windows clipboard.",
        "annotations": clipboard_annotations,
        "inputSchema": {
            "type": "object",
            "properties": {
                "action": { "type": "string", "enum": ["get", "set"] },
                "text": { "type": "string" }
            },
            "required": ["action"]
        }
    });

    json!({ "tools": [see_tool, find_tool, act_tool, quick_tool, guide_tool, clipboard_tool] })
}

fn handle_request(
    req: Value,
    exec: &Arc<Executor>,
    writer: Arc<Mutex<BufWriter<io::Stdout>>>,
    workers: &mut Vec<thread::JoinHandle<()>>,
) {
    workers.retain(|h| !h.is_finished());

    let id = match req.get("id") {
        Some(v) if !v.is_null() => v.clone(),
        _ => return, // JSON-RPC notification -> no response
    };

    let method = match req.get("method").and_then(|v| v.as_str()) {
        Some(m) => m,
        None => {
            send_json(
                &writer,
                &err_response(id, -32600, "Invalid Request: missing method"),
            );
            return;
        }
    };

    match method {
        "initialize" => {
            let proto = req
                .get("params")
                .and_then(|p| p.get("protocolVersion"))
                .and_then(|v| v.as_str())
                .unwrap_or("2024-11-05");
            let res = json!({
                "protocolVersion": proto,
                "capabilities": {
                    "tools": {}
                },
                "serverInfo": {
                    "name": "agy-skydive-mcp",
                    "version": "0.1.0"
                }
            });
            send_json(&writer, &ok_response(id, res));
        }
        "ping" => {
            send_json(&writer, &ok_response(id, json!({})));
        }
        "tools/list" => {
            send_json(&writer, &ok_response(id, tools_schema()));
        }
        "tools/call" => {
            let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
            let tool_name = params
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let tool_args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            let exec_c = Arc::clone(exec);

            let handle = thread::spawn(move || {
                let payload = match exec_c.dispatch(&tool_name, &tool_args) {
                    Ok(out) => {
                        let mut content = vec![json!({ "type": "text", "text": out.text })];
                        if let Some(b64) = out.image_jpeg_b64 {
                            content.push(json!({
                                "type": "image",
                                "data": b64,
                                "mimeType": "image/jpeg"
                            }));
                        }
                        json!({
                            "content": content,
                            "isError": false
                        })
                    }
                    Err(err_text) => json!({
                        "content": [{ "type": "text", "text": err_text }],
                        "isError": true
                    }),
                };
                send_json(&writer, &ok_response(id, payload));
            });
            workers.push(handle);
        }
        _ => {
            send_json(
                &writer,
                &err_response(id, -32601, &format!("Method not found: {method}")),
            );
        }
    }
}

fn main() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let state = AppState::new();
    safety::spawn_input_safety_hooks(Arc::clone(&state));
    let uia = UiaClient::spawn(state.clone());
    let overlay = OverlayHandle::spawn();
    let shutdown = Arc::new(AtomicBool::new(false));
    let exec = Arc::new(Executor::new(Arc::clone(&state), uia, overlay));
    fast_pipe::spawn(Arc::clone(&exec), Arc::clone(&state), Arc::clone(&shutdown));

    let stdin = io::stdin();
    let writer = Arc::new(Mutex::new(BufWriter::new(io::stdout())));
    let mut reader = io::BufReader::new(stdin.lock());
    let mut line = String::new();
    let mut workers: Vec<thread::JoinHandle<()>> = Vec::new();

    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                match serde_json::from_str::<Value>(trimmed) {
                    Ok(req) => handle_request(req, &exec, Arc::clone(&writer), &mut workers),
                    Err(e) => {
                        send_json(
                            &writer,
                            &err_response(Value::Null, -32700, &format!("Parse error: {e}")),
                        );
                    }
                }
            }
            Err(_) => break,
        }
    }

    shutdown.store(true, Ordering::SeqCst);
    state.trigger_abort();
    for h in workers {
        let _ = h.join();
    }
}
