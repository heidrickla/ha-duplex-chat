//! Read only completed assistant text from a one-shot run: OpenCode's JSON stream, Grok's and
//! Gemini CLI's JSON answer, or the plain text the other runtimes print.

use crate::identity::Runtime;
use serde::Deserialize;
use serde_json::Value;

pub const MAX_ANSWER_BYTES: usize = 64 * 1024;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Event<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    #[serde(rename = "sessionID")]
    session_id: &'a str,
    #[serde(default)]
    part: Value,
}

pub fn open_code_answer(output: &[u8]) -> Result<String, String> {
    let text = std::str::from_utf8(output).map_err(|_| "OpenCode output was not UTF-8")?;
    let mut session = None;
    let mut answer = String::new();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let event: Event<'_> =
            serde_json::from_str(line).map_err(|_| "invalid OpenCode JSON event")?;
        if event.session_id.is_empty()
            || *session.get_or_insert(event.session_id) != event.session_id
        {
            return Err("OpenCode emitted events from more than one session".into());
        }
        match event.kind {
            "error" => return Err("OpenCode returned an error event".into()),
            "text" => {
                let part = event.part["text"]
                    .as_str()
                    .ok_or("OpenCode text event was missing its text")?;
                answer.push_str(part);
            }
            _ => {}
        }
    }
    answer_text(&answer)
}

/// The answer of one headless run of `runtime`: Grok's `--output-format json` object carries
/// it in `text` (with `sessionId` and `stopReason`), Gemini CLI's in `response` (with `error`
/// on a failure); Cursor, Devin and Pi print it alone.
pub fn runtime_answer(runtime: Runtime, output: &[u8]) -> Result<String, String> {
    let text = std::str::from_utf8(output).map_err(|_| "the runtime's output was not UTF-8")?;
    let key = match runtime {
        Runtime::Grok => "text",
        Runtime::Gemini => "response",
        Runtime::Cursor | Runtime::Devin | Runtime::Pi => return answer_text(text),
    };
    let label = runtime.label();
    let doc: Value = serde_json::from_str(text.trim())
        .map_err(|_| format!("{label} did not answer with one JSON object"))?;
    if doc.get("error").is_some_and(|e| !e.is_null()) {
        return Err(format!("{label} returned an error"));
    }
    let answer = doc[key]
        .as_str()
        .ok_or_else(|| format!("{label}'s answer has no {key}"))?;
    answer_text(answer)
}

pub fn answer_text(answer: &str) -> Result<String, String> {
    let text = answer.trim();
    if text.is_empty() {
        return Err("the proxy command ended without an answer".into());
    }
    if text.len() > MAX_ANSWER_BYTES {
        return Err("the proxy answer exceeded the broker's message limit".into());
    }
    Ok(text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_single_open_code_call_reads_only_assistant_text() {
        let events = br#"{"type":"reasoning","sessionID":"fresh","part":{"text":"private"}}
{"type":"tool_use","sessionID":"fresh","part":{"state":{"output":"tool output"}}}
{"type":"text","sessionID":"fresh","part":{"text":"ans"}}
{"type":"text","sessionID":"fresh","part":{"text":"wer"}}"#;
        assert_eq!(open_code_answer(events).unwrap(), "answer");
        let mixed = br#"{"type":"text","sessionID":"fresh","part":{"text":"answer"}}
{"type":"text","sessionID":"old","part":{"text":"different input"}}"#;
        assert!(open_code_answer(mixed).is_err());
        assert!(open_code_answer(br#"{"type":"error","sessionID":"fresh"}"#).is_err());
        assert!(open_code_answer(b"").is_err());
        assert!(answer_text(&"x".repeat(MAX_ANSWER_BYTES + 1)).is_err());
    }

    #[test]
    fn a_runtime_answer_is_its_json_answer_field_or_its_printed_text() {
        let grok = br#"{"text":"ok","sessionId":"abc123","stopReason":"end_turn"}"#;
        assert_eq!(runtime_answer(Runtime::Grok, grok).unwrap(), "ok");
        let gemini = br#"{"response":"ok","stats":{"models":{}}}"#;
        assert_eq!(runtime_answer(Runtime::Gemini, gemini).unwrap(), "ok");
        let failed = br#"{"response":null,"error":{"type":"auth","message":"x"}}"#;
        assert!(runtime_answer(Runtime::Gemini, failed).is_err());
        assert!(runtime_answer(Runtime::Grok, b"not json").is_err());
        assert!(runtime_answer(Runtime::Grok, br#"{"sessionId":"x"}"#).is_err());
        assert_eq!(runtime_answer(Runtime::Pi, b"ok\n").unwrap(), "ok");
        assert!(runtime_answer(Runtime::Devin, b"\n").is_err());
    }
}
