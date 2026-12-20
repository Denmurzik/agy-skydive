use serde_json::{json, Value};
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const PIPE_PATH: &str = r"\\.\pipe\agy-skydive-fast";

fn context_path() -> PathBuf {
    resolve_context_path(std::env::var("USERPROFILE").ok().as_deref())
}

fn resolve_context_path(user_profile: Option<&str>) -> PathBuf {
    if let Some(profile) = user_profile.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(profile)
            .join(".gemini")
            .join("antigravity-cli")
            .join("skydive_context.txt");
    }
    std::env::temp_dir().join("skydive_context.txt")
}
const CONTEXT_MAX_AGE_MS: u128 = 900;
const PIPE_BUSY_RETRY_BUDGET_MS: u64 = 60;
const PIPE_BUSY_SLEEP_MS: u64 = 5;
const PIPE_CLIENT_TIMEOUT_MS: u64 = 220;
const WIN32_ERROR_PIPE_BUSY: i32 = 231;

const DESTRUCTIVE_RU_STEMS: &[&str] = &[
    "отправ",
    "закр",
    "переве",
    "перевод",
    "удал",
    "оплат",
    "куп",
    "формат",
    "подтверд",
    "стере",
    "сотр",
    "очист",
    "сброс",
    "спис",
    "выключ",
    "перезагруз",
    "выйт",
    "выход",
];

const DESTRUCTIVE_EN_PREFIXES: &[&str] = &[
    "confirm",
    "submit",
    "transfer",
    "erase",
    "wipe",
    "destroy",
    "reset",
    "quit",
    "exit",
    "checkout",
    "purchase",
    "order",
    "publish",
    "kill",
    "terminate",
    "delete",
    "remove",
    "close",
    "send",
    "pay",
    "buy",
    "shutdown",
    "reboot",
];

#[derive(Debug, PartialEq, Eq)]
enum ReflexAction {
    Quick(&'static str),
    LaunchApp(&'static str),
    ClickTarget(String),
}

impl ReflexAction {
    fn display_name(&self) -> String {
        match self {
            ReflexAction::Quick(a) => format!("quick({a})"),
            ReflexAction::LaunchApp(app) => format!("launch_app({app})"),
            ReflexAction::ClickTarget(q) => format!("click_target({q})"),
        }
    }

    fn pipe_request(&self) -> Value {
        match self {
            ReflexAction::Quick(action) => json!({ "op": "quick", "action": action }),
            ReflexAction::LaunchApp(app) => json!({ "op": "launch_app", "app": app }),
            ReflexAction::ClickTarget(query) => json!({ "op": "click_target", "query": query }),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum PipeError {
    Unavailable,
    TimedOut,
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedInput {
    is_voice: bool,
    phrase: String,
}

fn empty_output() -> Value {
    json!({
        "injectSteps": [],
        "terminationBehavior": ""
    })
}

fn inject_output(message: &str) -> Value {
    json!({
        "injectSteps": [
            {
                "systemMessage": {
                    "systemMessage": message
                }
            }
        ],
        "terminationBehavior": ""
    })
}

fn main() {
    let mut raw = String::new();
    if io::stdin().read_to_string(&mut raw).is_err() || raw.trim().is_empty() {
        print_json(&empty_output());
        return;
    }
    let force = std::env::var("SKYDIVE_PREINVOKE_FORCE").ok().as_deref() == Some("1");
    let out = handle_stdin(&raw, force);
    print_json(&out);
}

fn print_json(val: &Value) {
    if let Ok(line) = serde_json::to_string(val) {
        let stdout = io::stdout();
        let mut handle = stdout.lock();
        let _ = handle.write_all(line.as_bytes());
        let _ = handle.write_all(b"\n");
        let _ = handle.flush();
    } else {
        let _ = io::stdout().write_all(b"{\"injectSteps\":[],\"terminationBehavior\":\"\"}\n");
    }
}

fn is_first_invocation(input: &Value) -> bool {
    match input.get("invocationNum") {
        None | Some(Value::Null) => true,
        Some(v) => v.as_u64() == Some(0),
    }
}

fn should_activate(is_voice: bool, force: bool) -> bool {
    is_voice || force
}

fn handle_stdin(raw: &str, force: bool) -> Value {
    let Ok(input) = serde_json::from_str::<Value>(raw) else {
        return empty_output();
    };
    if !is_first_invocation(&input) {
        return empty_output();
    }
    let last_input = input
        .get("lastUserInput")
        .and_then(Value::as_str)
        .unwrap_or("");
    if last_input.trim().is_empty() && !force {
        return empty_output();
    }

    let parsed = parse_user_input(last_input);
    if !should_activate(parsed.is_voice, force) {
        return empty_output();
    }

    let norm = normalize_phrase(&parsed.phrase);
    let mut allow_pipe_context = true;

    if !norm.is_empty() && !is_destructive(&norm) {
        if let Some(reflex) = parse_reflex(&norm) {
            let t0 = Instant::now();
            match pipe_call(&reflex.pipe_request()) {
                Ok(resp) => {
                    if resp.get("ok").and_then(Value::as_bool) == Some(true) {
                        let ms = t0.elapsed().as_millis();
                        let msg = format!(
                            "[REFLEX_DONE: {} executed in {}ms. Do NOT call any tools. Reply in 1-2 Russian words (e.g. \"Готово.\").]",
                            reflex.display_name(),
                            ms
                        );
                        return inject_output(&msg);
                    }
                }
                Err(PipeError::TimedOut | PipeError::Unavailable) => {
                    // Server unavailable or stalled: do not spend a second timeout on pipe context.
                    allow_pipe_context = false;
                }
            }
        }
    }

    match load_live_context(now_utc_ms(), allow_pipe_context) {
        Some(ctx) => inject_output(&format!("[SKYDIVE_LIVE_CONTEXT]\n{ctx}")),
        None => empty_output(),
    }
}

fn parse_user_input(raw: &str) -> ParsedInput {
    let stripped = strip_metadata_blocks(raw);
    let (outside, paired_blocks) = extract_paired_talker_blocks(&stripped);
    let outside_clean = collapse_ws(&strip_xml_tags(&outside));

    if let Some(last_block) = paired_blocks.last() {
        let cleaned_block = strip_xml_tags(last_block);
        if let Some(user_line) = extract_latest_user_line(&cleaned_block) {
            return ParsedInput {
                is_voice: true,
                phrase: user_line,
            };
        }
        if !outside_clean.is_empty() {
            return ParsedInput {
                is_voice: true,
                phrase: outside_clean,
            };
        }
        return ParsedInput {
            is_voice: true,
            phrase: collapse_ws(&cleaned_block),
        };
    }

    ParsedInput {
        is_voice: false,
        phrase: outside_clean,
    }
}

fn strip_metadata_blocks(input: &str) -> String {
    let s = strip_paired_tag(input, "<voice_instructions>", "</voice_instructions>");
    let s = strip_paired_tag(&s, "<ADDITIONAL_METADATA>", "</ADDITIONAL_METADATA>");
    strip_paired_tag(&s, "<USER_SETTINGS_CHANGE>", "</USER_SETTINGS_CHANGE>")
}

fn strip_paired_tag(input: &str, open_tag: &str, close_tag: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(open_idx) = rest.find(open_tag) {
        let after_open = &rest[open_idx + open_tag.len()..];
        let Some(close_rel) = after_open.find(close_tag) else {
            break;
        };
        out.push_str(&rest[..open_idx]);
        out.push(' ');
        rest = &after_open[close_rel + close_tag.len()..];
    }
    out.push_str(rest);
    out
}

fn extract_paired_talker_blocks(input: &str) -> (String, Vec<String>) {
    const OPEN: &str = "<talker_agent_context>";
    const CLOSE: &str = "</talker_agent_context>";

    let mut outside = String::with_capacity(input.len());
    let mut blocks = Vec::new();
    let mut rest = input;

    while let Some(close_idx) = rest.find(CLOSE) {
        let before_close = &rest[..close_idx];
        if let Some(open_idx) = before_close.rfind(OPEN) {
            outside.push_str(&rest[..open_idx]);
            outside.push(' ');
            blocks.push(rest[open_idx + OPEN.len()..close_idx].to_string());
        } else {
            outside.push_str(&rest[..close_idx + CLOSE.len()]);
            outside.push(' ');
        }
        rest = &rest[close_idx + CLOSE.len()..];
    }
    outside.push_str(rest);

    (outside, blocks)
}

fn strip_leading_timestamp(line: &str) -> (bool, &str) {
    let trimmed = line.trim_start();
    if let Some(rest) = trimmed.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            let inside = &rest[..end];
            if inside.chars().any(|c| c.is_ascii_digit())
                && (inside.contains(':') || inside.contains('-'))
            {
                return (true, rest[end + 1..].trim_start());
            }
        }
    }
    (false, trimmed)
}

fn unquote_utterance(s: &str) -> String {
    let mut t = s.trim();
    loop {
        let next = if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
            &t[1..t.len() - 1]
        } else if t.len() >= 2 && t.starts_with('\'') && t.ends_with('\'') {
            &t[1..t.len() - 1]
        } else if t.starts_with('«') && t.ends_with('»') {
            &t['«'.len_utf8()..t.len() - '»'.len_utf8()]
        } else {
            break;
        };
        t = next.trim();
    }
    collapse_ws(t)
}

fn extract_latest_user_line(block: &str) -> Option<String> {
    let mut latest_untimestamped: Option<String> = None;

    for line in block.lines().rev() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (had_ts, after_ts) = strip_leading_timestamp(trimmed);
        let Some((key, val)) = after_ts.split_once(':') else {
            continue;
        };
        let key_low = key.trim().to_lowercase();
        if !matches!(
            key_low.as_str(),
            "user" | "пользователь" | "transcript" | "utterance" | "request"
        ) {
            continue;
        }
        let cand = unquote_utterance(val);
        if cand.is_empty() {
            continue;
        }
        if had_ts {
            return Some(cand);
        }
        if latest_untimestamped.is_none() {
            latest_untimestamped = Some(cand);
        }
    }

    latest_untimestamped
}

fn strip_xml_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for ch in s.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn normalize_phrase(s: &str) -> String {
    let trimmed = s.trim().trim_matches(|c: char| {
        matches!(
            c,
            '.' | ',' | '!' | '?' | ';' | ':' | '«' | '»' | '"' | '\'' | '—' | '–' | '-'
        )
    });
    collapse_ws(trimmed).to_lowercase().replace('ё', "е")
}

fn is_destructive(norm: &str) -> bool {
    if norm == "выключи звук" {
        return false;
    }
    if DESTRUCTIVE_RU_STEMS.iter().any(|stem| norm.contains(stem)) {
        return true;
    }
    norm.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .any(|w| DESTRUCTIVE_EN_PREFIXES.iter().any(|p| w.starts_with(p)))
}

fn parse_reflex(norm: &str) -> Option<ReflexAction> {
    let quick = match norm {
        "пауза" | "поставь на паузу" | "плей" | "продолжи" | "pause" | "play" => {
            Some("play_pause")
        }
        "дальше" | "следующий" | "следующий трек" | "next" => Some("next_track"),
        "предыдущий" | "предыдущий трек" | "prev" => Some("prev_track"),
        "громче" | "сделай громче" => Some("vol_up"),
        "тише" | "сделай тише" => Some("vol_down"),
        "выключи звук" | "без звука" | "мьют" | "mute" => Some("mute"),
        "скролл вниз" | "прокрути вниз" | "листай вниз" | "ниже" => Some("scroll_down"),
        "скролл вверх" | "прокрути вверх" | "листай вверх" | "выше" => Some("scroll_up"),
        "назад" => Some("back"),
        "весь экран" | "на весь экран" | "полный экран" => Some("fullscreen"),
        "сверни" | "сверни окно" => Some("minimize"),
        _ => None,
    };
    if let Some(action) = quick {
        return Some(ReflexAction::Quick(action));
    }

    let app = match norm {
        "открой спотифай" | "открой spotify" => Some("spotify"),
        "открой телеграм" | "открой telegram" => Some("telegram"),
        "открой календарь" => Some("calendar"),
        "открой браузер" | "открой зен" | "открой zen" => Some("zen"),
        "открой блокнот" => Some("notepad"),
        "открой калькулятор" => Some("calculator"),
        _ => None,
    };
    if let Some(app_id) = app {
        return Some(ReflexAction::LaunchApp(app_id));
    }

    let target_raw = norm
        .strip_prefix("нажми ")
        .or_else(|| norm.strip_prefix("кликни "))?;
    let target = target_raw
        .strip_prefix("на ")
        .unwrap_or(target_raw)
        .trim();
    if is_safe_click_target(target) {
        return Some(ReflexAction::ClickTarget(target.to_string()));
    }
    None
}

fn is_safe_click_target(target: &str) -> bool {
    if target.is_empty() {
        return false;
    }
    let words: Vec<&str> = target.split_whitespace().collect();
    if words.is_empty() || words.len() > 3 {
        return false;
    }
    target
        .chars()
        .all(|c| c.is_alphanumeric() || c == ' ' || c == '-' || c == '_')
}

fn parse_context_ts_ms(text: &str) -> Option<u128> {
    let first = text.lines().next()?;
    let rest = first.strip_prefix("TS_MS=")?;
    let num = rest.split_whitespace().next()?;
    num.parse::<u128>().ok()
}

fn is_context_fresh(text: &str, now_ms: u128) -> bool {
    let Some(ts_ms) = parse_context_ts_ms(text) else {
        return false;
    };
    now_ms.abs_diff(ts_ms) <= CONTEXT_MAX_AGE_MS
}

fn now_utc_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn load_live_context(now_ms: u128, allow_pipe: bool) -> Option<String> {
    if let Ok(text) = fs::read_to_string(context_path()) {
        if !text.trim().is_empty() && is_context_fresh(&text, now_ms) {
            return Some(text);
        }
    }
    if !allow_pipe {
        return None;
    }
    let resp = pipe_call(&json!({ "op": "context" })).ok()?;
    if resp.get("ok").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    resp.get("context")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
}

fn open_pipe_with_busy_retry(pipe_path: &str, retry_budget: Duration) -> io::Result<fs::File> {
    let deadline = Instant::now() + retry_budget;
    loop {
        match OpenOptions::new().read(true).write(true).open(pipe_path) {
            Ok(f) => return Ok(f),
            Err(e) if e.raw_os_error() == Some(WIN32_ERROR_PIPE_BUSY) => {
                if Instant::now() >= deadline {
                    return Err(e);
                }
                let remaining = deadline.saturating_duration_since(Instant::now());
                thread::sleep(remaining.min(Duration::from_millis(PIPE_BUSY_SLEEP_MS)));
            }
            Err(e) => return Err(e),
        }
    }
}

fn pipe_call(req: &Value) -> Result<Value, PipeError> {
    pipe_call_with_timeout(
        PIPE_PATH,
        req,
        Duration::from_millis(PIPE_CLIENT_TIMEOUT_MS),
        Duration::from_millis(PIPE_BUSY_RETRY_BUDGET_MS),
    )
}

fn pipe_call_with_timeout(
    pipe_path: &str,
    req: &Value,
    timeout: Duration,
    busy_retry_budget: Duration,
) -> Result<Value, PipeError> {
    let mut line = serde_json::to_string(req).map_err(|_| PipeError::Unavailable)?;
    line.push('\n');
    let path = pipe_path.to_string();
    let (tx, rx) = mpsc::sync_channel::<Option<Value>>(1);

    thread::spawn(move || {
        let res = (|| -> Option<Value> {
            let mut file = open_pipe_with_busy_retry(&path, busy_retry_budget).ok()?;
            file.write_all(line.as_bytes()).ok()?;
            file.flush().ok()?;

            let mut reader = BufReader::new(file);
            let mut resp_line = String::new();
            let n = reader.read_line(&mut resp_line).ok()?;
            if n == 0 {
                return None;
            }
            serde_json::from_str::<Value>(resp_line.trim()).ok()
        })();
        let _ = tx.send(res);
    });

    match rx.recv_timeout(timeout) {
        Ok(Some(v)) => Ok(v),
        Ok(None) | Err(mpsc::RecvTimeoutError::Disconnected) => Err(PipeError::Unavailable),
        Err(mpsc::RecvTimeoutError::Timeout) => Err(PipeError::TimedOut),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invocation_num_gate_and_invalid_json_fail_open() {
        let empty = empty_output();
        assert_eq!(handle_stdin("not json", true), empty);
        assert_eq!(
            handle_stdin(r#"{"invocationNum":1,"lastUserInput":"пауза"}"#, true),
            empty
        );
        assert_eq!(
            handle_stdin(
                r#"{"invocationNum":3,"lastUserInput":"<talker_agent_context>пауза</talker_agent_context>"}"#,
                false
            ),
            empty
        );
        assert!(!is_first_invocation(&json!({"invocationNum": 1})));
        assert!(!is_first_invocation(&json!({"invocationNum": 3})));
        assert!(!is_first_invocation(&json!({"invocationNum": "0"})));
        assert!(!is_first_invocation(&json!({"invocationNum": -1})));
        assert!(is_first_invocation(&json!({"invocationNum": 0})));
        assert!(is_first_invocation(&json!({"invocationNum": null})));
        assert!(is_first_invocation(&json!({"lastUserInput": "пауза"})));
    }

    #[test]
    fn protojson_output_shape_is_strict() {
        let e = empty_output();
        let eo = e.as_object().unwrap();
        assert_eq!(eo.len(), 2);
        assert_eq!(e["injectSteps"], json!([]));
        assert_eq!(e["terminationBehavior"], json!(""));

        let i = inject_output("hello");
        let io = i.as_object().unwrap();
        assert_eq!(io.len(), 2);
        assert_eq!(
            i["injectSteps"][0]["systemMessage"]["systemMessage"],
            json!("hello")
        );
        assert_eq!(i["terminationBehavior"], json!(""));
        assert!(i.get("additionalContext").is_none());
    }

    #[test]
    fn real_198752c1_voice_transcripts_parse_latest_timestamped_user_line() {
        // Real L67: multiple turns + timestamped Russian utterance + untimestamped English handoff + ADDITIONAL_METADATA
        let l67 = concat!(
            "<USER_REQUEST>\n",
            "<talker_agent_context>\n",
            "[2026-12-19T01:34:02-08:00] talker: \"I'll launch Spotify and load your favorites.\"\n",
            "[2026-12-19T01:34:01-08:00] user: \"escuchar\"\n",
            "[2026-12-19T01:34:23-08:00] talker: \"Запускаю воспроизведение ваших любимых треков в Spotify.\"\n",
            "[2026-12-19T01:34:38-08:00] user: \"Поставь на паузу.\"\n",
            "user: \"Pause the music in Spotify\"\n",
            "[2026-12-19T01:34:38-08:00] talker: \"To pause your music, I'll\"\n",
            "</talker_agent_context>\n",
            "</USER_REQUEST>\n",
            "<ADDITIONAL_METADATA>\n",
            "The current local time is: 2026-12-19T16:33:53+07:00.\n",
            "</ADDITIONAL_METADATA>"
        );
        let parsed67 = parse_user_input(l67);
        assert!(parsed67.is_voice);
        assert_eq!(parsed67.phrase, "Поставь на паузу.");
        let norm67 = normalize_phrase(&parsed67.phrase);
        assert_eq!(norm67, "поставь на паузу");
        assert_eq!(parse_reflex(&norm67), Some(ReflexAction::Quick("play_pause")));

        // Real L1: <voice_instructions> mentioning unclosed <talker_agent_context> prose BEFORE real paired block
        let l1 = concat!(
            "<USER_REQUEST>\n",
            "<voice_instructions>\n",
            "With <talker_agent_context>, a live voice handles casual chat, sends tasks here, and speaks your reply.\n",
            "<talker_agent_context> lists timestamped user and talker lines oldest first.\n",
            "</voice_instructions>\n",
            "<talker_agent_context>\n",
            "[2026-12-19T01:28:28-08:00] user: \"Покажи, где кнопка свернуть окно.\"\n",
            "user: \"Покажи, где кнопка свернуть окно.\"\n",
            "[2026-12-19T01:28:30-08:00] talker: \"To help you find it, I'll check\"\n",
            "</talker_agent_context>\n",
            "</USER_REQUEST>\n",
            "<ADDITIONAL_METADATA>\n",
            "The current local time is: 2026-12-19T16:27:45+07:00.\n",
            "</ADDITIONAL_METADATA>\n",
            "<USER_SETTINGS_CHANGE>\n",
            "The user changed setting `Model Selection`.\n",
            "</USER_SETTINGS_CHANGE>"
        );
        let parsed1 = parse_user_input(l1);
        assert!(parsed1.is_voice);
        assert_eq!(parsed1.phrase, "Покажи, где кнопка свернуть окно.");

        // Real L22: only timestamped user line (no untimestamped handoff)
        let l22 = concat!(
            "<USER_REQUEST>\n",
            "<talker_agent_context>\n",
            "[2026-12-19T01:29:26-08:00] talker: \"на весь экран.\"\n",
            "[2026-12-19T01:29:26-08:00] user: \"Покажи мне, где создать.\"\n",
            "[2026-12-19T01:29:37-08:00] talker: \"Сейчас найду кнопку создания\"\n",
            "</talker_agent_context>\n",
            "</USER_REQUEST>\n",
            "<ADDITIONAL_METADATA>\n",
            "The current local time is: 2026-12-19T16:28:52+07:00.\n",
            "</ADDITIONAL_METADATA>"
        );
        let parsed22 = parse_user_input(l22);
        assert!(parsed22.is_voice);
        assert_eq!(parsed22.phrase, "Покажи мне, где создать.");

        // Real L53: multi-turn oldest-first must pick LATEST user turn, not earlier turn
        let l53 = concat!(
            "<USER_REQUEST>\n",
            "<talker_agent_context>\n",
            "[2026-12-19T01:33:23-08:00] user: \"Можешь открыть терминал и вписать туда команду ag?\"\n",
            "[2026-12-19T01:33:34-08:00] talker: \"Открыл вкладку\"\n",
            "[2026-12-19T01:33:41-08:00] user: \"Смену закрой.\"\n",
            "user: \"Close the shift.\"\n",
            "[2026-12-19T01:33:41-08:00] talker: \"To close your shift, I'll access\"\n",
            "</talker_agent_context>\n",
            "</USER_REQUEST>"
        );
        let parsed53 = parse_user_input(l53);
        assert!(parsed53.is_voice);
        assert_eq!(parsed53.phrase, "Смену закрой.");
        assert!(is_destructive(&normalize_phrase(&parsed53.phrase)));

        // Multiple paired blocks -> takes the LAST paired block
        let multi_blocks = "<talker_agent_context>\n[2026-12-19T01:00:00-08:00] user: \"Пауза\"\n</talker_agent_context>\n<talker_agent_context>\n[2026-12-19T01:05:00-08:00] user: \"Громче.\"\n</talker_agent_context>";
        let parsed_multi = parse_user_input(multi_blocks);
        assert!(parsed_multi.is_voice);
        assert_eq!(parsed_multi.phrase, "Громче.");

        // Fallback to latest untimestamped user: line when no timestamped user: line exists
        let unts = "<talker_agent_context>\nuser: \"Пауза\"\nuser: \"Открой спотифай.\"\n</talker_agent_context>";
        let parsed_unts = parse_user_input(unts);
        assert!(parsed_unts.is_voice);
        assert_eq!(parsed_unts.phrase, "Открой спотифай.");
    }

    #[test]
    fn voice_mode_requires_paired_talker_context_and_never_hijacks_coding_chats() {
        let empty = empty_output();

        // Ordinary coding replies and prompts MUST return empty with zero side effects
        for coding_prompt in [
            "продолжи",
            "дальше",
            "назад",
            "next",
            "prev",
            "напиши тесты",
            "покажи план",
            "открой спотифай",
            "нажми сохранить",
            "fix src/main.rs",
            "With <talker_agent_context>, a live voice handles casual chat.",
            "<voice_instructions>With <talker_agent_context>, a live voice...</voice_instructions>\nпродолжи",
        ] {
            let parsed = parse_user_input(coding_prompt);
            assert!(!parsed.is_voice, "false voice detection: {coding_prompt}");
            assert!(!should_activate(parsed.is_voice, false));

            let stdin_json = json!({
                "invocationNum": 0,
                "lastUserInput": coding_prompt
            })
            .to_string();
            assert_eq!(
                handle_stdin(&stdin_json, false),
                empty,
                "coding chat hijacked or polluted: {coding_prompt}"
            );
        }

        // Explicit force activates even without voice context
        assert!(should_activate(false, true));
        // Paired <talker_agent_context>...</talker_agent_context> activates automatically
        assert!(should_activate(true, false));
    }

    #[test]
    fn destructive_denylist_blocks_ru_imperative_infinitive_and_en_buttons() {
        for bad in [
            // Russian infinitive UI button labels (must NEVER auto-click!)
            "нажми отправить",
            "нажми закрыть",
            "нажми перевести",
            "нажми удалить",
            "нажми оплатить",
            "нажми купить",
            "нажми подтвердить",
            "нажми сбросить",
            "нажми стереть",
            "нажми очистить",
            "нажми списать",
            "нажми выйти",
            "нажми выход",
            "выключи компьютер",
            "выключить пк",
            "перезагрузить систему",
            // Russian imperative forms
            "закрой браузер",
            "удали файл",
            "отправь сообщение",
            "оплати заказ",
            "купи подписку",
            "переведи деньги",
            "перевод средств",
            "отформатируй диск",
            "выключи пк",
            "перезагрузи компьютер",
            "сотри данные",
            "Окей, выключай, закрывай Spotify.",
            // English destructive verbs & UI labels
            "нажми confirm",
            "нажми submit",
            "нажми transfer",
            "нажми erase",
            "нажми wipe",
            "нажми destroy",
            "нажми reset",
            "нажми quit",
            "нажми exit",
            "нажми checkout",
            "нажми purchase",
            "нажми order",
            "нажми publish",
            "нажми kill",
            "нажми terminate",
            "close window",
            "delete account",
            "remove item",
            "send email",
            "pay invoice",
            "buy now",
            "shutdown pc",
            "reboot system",
        ] {
            assert!(is_destructive(&normalize_phrase(bad)), "missed: {bad}");
        }

        for safe in [
            "пауза",
            "поставь на паузу",
            "выключи звук",
            "play",
            "display brightness",
            "открой спотифай",
            "нажми сохранить",
            "нажми далее",
        ] {
            assert!(!is_destructive(&normalize_phrase(safe)), "false positive: {safe}");
        }
    }

    #[test]
    fn reflex_parser_matches_all_groups_and_uses_allowlisted_launch_app() {
        assert_eq!(parse_reflex("пауза"), Some(ReflexAction::Quick("play_pause")));
        assert_eq!(parse_reflex("поставь на паузу"), Some(ReflexAction::Quick("play_pause")));
        assert_eq!(parse_reflex("следующий трек"), Some(ReflexAction::Quick("next_track")));
        assert_eq!(parse_reflex("prev"), Some(ReflexAction::Quick("prev_track")));
        assert_eq!(parse_reflex("сделай громче"), Some(ReflexAction::Quick("vol_up")));
        assert_eq!(parse_reflex("тише"), Some(ReflexAction::Quick("vol_down")));
        assert_eq!(parse_reflex("выключи звук"), Some(ReflexAction::Quick("mute")));
        assert_eq!(parse_reflex("без звука"), Some(ReflexAction::Quick("mute")));
        assert_eq!(parse_reflex("прокрути вниз"), Some(ReflexAction::Quick("scroll_down")));
        assert_eq!(parse_reflex("выше"), Some(ReflexAction::Quick("scroll_up")));
        assert_eq!(parse_reflex("назад"), Some(ReflexAction::Quick("back")));
        assert_eq!(parse_reflex("на весь экран"), Some(ReflexAction::Quick("fullscreen")));
        assert_eq!(parse_reflex("сверни окно"), Some(ReflexAction::Quick("minimize")));

        assert_eq!(parse_reflex("открой спотифай"), Some(ReflexAction::LaunchApp("spotify")));
        assert_eq!(parse_reflex("открой telegram"), Some(ReflexAction::LaunchApp("telegram")));
        assert_eq!(parse_reflex("открой календарь"), Some(ReflexAction::LaunchApp("calendar")));
        assert_eq!(parse_reflex("открой зен"), Some(ReflexAction::LaunchApp("zen")));
        assert_eq!(parse_reflex("открой блокнот"), Some(ReflexAction::LaunchApp("notepad")));
        assert_eq!(parse_reflex("открой калькулятор"), Some(ReflexAction::LaunchApp("calculator")));

        assert_eq!(
            ReflexAction::LaunchApp("spotify").pipe_request(),
            json!({ "op": "launch_app", "app": "spotify" })
        );

        assert_eq!(
            parse_reflex("нажми сохранить"),
            Some(ReflexAction::ClickTarget("сохранить".into()))
        );
        assert_eq!(
            parse_reflex("кликни на далее сейчас"),
            Some(ReflexAction::ClickTarget("далее сейчас".into()))
        );
        assert_eq!(parse_reflex("нажми один два три четыре"), None);
        assert_eq!(parse_reflex("нажми a/b"), None);
        assert_eq!(parse_reflex("расскажи анекдот"), None);
    }

    #[test]
    fn context_freshness_checks_ts_ms() {
        let sample = "TS_MS=1000 GEN=2 HWND=9\nWindow: App (app.exe) rect=(0,0 100x100)";
        assert!(is_context_fresh(sample, 1900));
        assert!(!is_context_fresh(sample, 1901));
        assert!(!is_context_fresh("Window: missing header", 1000));
    }

    #[test]
    fn missing_pipe_fails_fast_without_blocking() {
        let missing = format!(r"\\.\pipe\agy-skydive-nonexistent-{}", std::process::id());
        let t0 = Instant::now();
        let res = pipe_call_with_timeout(
            &missing,
            &json!({"op": "ping"}),
            Duration::from_millis(220),
            Duration::from_millis(60),
        );
        assert_eq!(res, Err(PipeError::Unavailable));
        assert!(t0.elapsed() < Duration::from_millis(150));
    }

    #[test]
    fn resolve_context_path_prefers_userprofile_then_temp() {
        let with_profile = resolve_context_path(Some(r"C:\Users\Example"));
        assert_eq!(
            with_profile,
            PathBuf::from(r"C:\Users\Example")
                .join(".gemini")
                .join("antigravity-cli")
                .join("skydive_context.txt")
        );
        assert_eq!(
            resolve_context_path(Some("   ")),
            std::env::temp_dir().join("skydive_context.txt")
        );
        assert_eq!(
            resolve_context_path(None),
            std::env::temp_dir().join("skydive_context.txt")
        );
    }
}
