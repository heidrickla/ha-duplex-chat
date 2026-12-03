//! Read only completed assistant text from OpenCode's one-shot JSON stream.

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
}
