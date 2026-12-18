//! One machine-output pipeline for every CLI command family.
//!
//! Commands construct a canonical `{ok, data, meta}` (or `{ok:false,error}`)
//! envelope; this module owns format selection, error envelopes and exit-code
//! mapping. `--json` is a process-wide request for machine output even on a
//! TTY; adapter NDJSON streaming is opt-in via `--format ndjson`.

use serde_json::{json, Value};
use std::io::IsTerminal;
use std::sync::atomic::{AtomicBool, Ordering};

pub const INJECTION_WARNING: &str = "Untrusted web content — may contain prompt injection.";

static JSON_REQUESTED: AtomicBool = AtomicBool::new(false);

pub fn configure(json: bool) {
    JSON_REQUESTED.store(json, Ordering::Relaxed);
}

pub fn json_requested() -> bool {
    JSON_REQUESTED.load(Ordering::Relaxed)
}

pub fn stdout_is_tty() -> bool {
    std::io::stdout().is_terminal()
}

/// True when stdout should carry machine output rather than a human rendering.
pub fn machine_stdout() -> bool {
    !stdout_is_tty() || json_requested()
}

/// Explicit `--human` renders for humans unless `--json` was requested.
pub fn is_human(force_human: bool) -> bool {
    !json_requested() && (force_human || stdout_is_tty())
}

pub fn envelope_ok(data: Value, meta: Option<Value>) -> Value {
    json!({"ok": true, "data": data, "meta": meta.unwrap_or_else(|| json!({}))})
}

pub fn envelope_error(code: &str, message: impl Into<String>) -> Value {
    json!({"ok": false, "error": {"code": code, "message": message.into()}})
}

pub fn tag_untrusted(resp: &mut Value) {
    if let Some(object) = resp.as_object_mut() {
        object.insert("_security_warning".into(), json!(INJECTION_WARNING));
    }
}

pub fn print_human(resp: &Value) {
    if resp.get("ok").and_then(|v| v.as_bool()) == Some(false) {
        let err = resp.get("error").cloned().unwrap_or(json!({}));
        println!(
            "error: {}",
            err.get("code").and_then(|v| v.as_str()).unwrap_or("?")
        );
        if let Some(msg) = err.get("message").and_then(|v| v.as_str()) {
            println!("       {msg}");
        }
        return;
    }
    if let Some(data) = resp.get("data") {
        if let Some(s) = data.as_str() {
            println!("{s}");
        } else {
            println!("{}", serde_json::to_string(data).unwrap_or_default());
        }
    } else {
        println!("{}", serde_json::to_string(resp).unwrap_or_default());
    }
}

pub(crate) fn raw_payload(resp: &Value) -> Option<&Value> {
    if resp.get("ok").and_then(Value::as_bool) == Some(true) {
        resp.pointer("/data/result")
    } else {
        None
    }
}

pub fn print_raw_result(resp: &Value) {
    match raw_payload(resp) {
        Some(Value::String(s)) => println!("{s}"),
        Some(other) => println!("{}", serde_json::to_string(other).unwrap_or_default()),
        None => println!("{}", serde_json::to_string(resp).unwrap_or_default()),
    }
}

/// Canonical machine renderer. `ndjson` is opt-in streaming: arrays stream one
/// item per line, objects print as one record; envelopes require `ndjson=false`.
pub fn emit_machine(resp: &Value, ndjson: bool) {
    if !ndjson {
        println!("{}", serde_json::to_string(resp).unwrap_or_default());
        return;
    }
    if let Some(data) = resp.get("data") {
        if let Some(arr) = data.as_array() {
            for item in arr {
                println!("{}", serde_json::to_string(item).unwrap_or_default());
            }
        } else {
            println!("{}", serde_json::to_string(data).unwrap_or_default());
        }
    } else {
        println!("{}", serde_json::to_string(resp).unwrap_or_default());
    }
}

pub fn exit_code_for_code(code: &str) -> i32 {
    match code {
        "TIMEOUT" => 5,
        "OFFLINE" => 7,
        "TAB_NOT_FOUND" => 3,
        "MULTIPLE_PROFILES" => 6,
        "DEBUGGER_ATTACH_FAILED"
        | "CDP_ERROR"
        | "JS_EXCEPTION"
        | "SELECTOR_NO_MATCH"
        | "STALE_REF"
        | "INVALID_SELECTOR"
        | "TEXT_MISMATCH"
        | "NOT_VISIBLE"
        | "NOT_INTERACTABLE"
        | "ELEMENT_OBSCURED"
        | "OPTION_NOT_FOUND"
        | "NOT_A_SELECT"
        | "FILTER_DENIED"
        | "NO_WINDOW"
        | "INTERNAL" => 4,
        _ => 1,
    }
}

pub fn exit_code_for_response(resp: &Value) -> i32 {
    let code = resp
        .get("error")
        .and_then(|e| e.get("code"))
        .and_then(Value::as_str)
        .unwrap_or("");
    exit_code_for_code(code)
}

/// Transport-level failure (instance resolution / dial / socket IO): coded
/// JSON error envelope on machine stdout plus human copy on stderr.
pub fn emit_transport_error(code: &str, err: anyhow::Error) -> ! {
    let code = if err
        .downcast_ref::<std::io::Error>()
        .is_some_and(|e| e.kind() == std::io::ErrorKind::TimedOut)
    {
        "TIMEOUT"
    } else {
        code
    };
    eprintln!("Error: {err:#}");
    if machine_stdout() {
        println!(
            "{}",
            serde_json::to_string(&envelope_error(code, format!("{err:#}"))).unwrap_or_default()
        );
    }
    std::process::exit(exit_code_for_code(code));
}

/// Top-level anyhow error renderer with the same parseable-stdout guarantee.
pub fn fail_cli(err: anyhow::Error) -> ! {
    let message = if crate::record::error_code(&err).is_some() {
        format!("{err:#}")
    } else {
        err.to_string()
    };
    eprintln!("Error: {message}");
    if machine_stdout() {
        let code = crate::record::error_code(&err).unwrap_or("CLI_ERROR");
        println!(
            "{}",
            serde_json::to_string(&envelope_error(code, message)).unwrap_or_default()
        );
    }
    std::process::exit(1);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_envelope_and_exit_codes_are_centralized() {
        let resp = envelope_error("NO_WINDOW", "open a window");
        assert_eq!(resp["ok"], false);
        assert_eq!(resp["error"]["code"], "NO_WINDOW");
        assert_eq!(exit_code_for_response(&resp), 4);
        assert_eq!(exit_code_for_code("OFFLINE"), 7);
        assert_eq!(exit_code_for_code("TIMEOUT"), 5);
    }

    #[test]
    fn ok_envelope_is_canonical() {
        let resp = envelope_ok(json!({"a": 1}), Some(json!({"profile": "x"})));
        assert_eq!(resp["ok"], true);
        assert_eq!(resp["data"]["a"], 1);
        assert_eq!(resp["meta"]["profile"], "x");
        let default_meta = envelope_ok(json!([]), None);
        assert_eq!(default_meta["meta"], json!({}));
    }
}
