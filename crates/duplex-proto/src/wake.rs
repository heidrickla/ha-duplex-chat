//! The line that wakes a session. Every component that wakes one sends this text.

/// The MCP server name `duplex setup` registers; the wake line names it.
pub const MCP_SERVER_NAME: &str = "duplex";

/// Codex queues the line and exits successfully even when opening the thread failed.
pub const CODEX_RESUME_WARNING: &str = "Warning: message was queued, but could not resume thread";

/// The fixed wake line: ids only, never message text or sender names, so the message
/// reaches the session through `bridge_receive` as tool data, not as a prompt.
pub fn wake_line(session: &str, message: &str, kind: &str) -> String {
    format!(
        "[duplex-chat] You've got mail for session {session}: message {message} is waiting in a \
         {kind} conversation. Read it with the {MCP_SERVER_NAME} tool bridge_receive. Reply only when needed \
         using bridge_send."
    )
}

/// The one wake line a Codex thread gets while none is outstanding: no message and no id, so a
/// thread holds at most one however many messages wait. The messages reach the session through
/// `bridge_receive`.
pub const NOTICE_LINE: &str = "duplex-chat: you have mail; read it with bridge_receive. Reply only when needed using bridge_send.";

const PREVIOUS_NOTICE_LINE: &str =
    "duplex-chat: you have mail; read it with bridge_receive and reply with bridge_send.";

/// A queued line can outlive the adapter version that wrote it.
pub fn is_notice_line(text: &str) -> bool {
    matches!(text.trim(), NOTICE_LINE | PREVIOUS_NOTICE_LINE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_notice_names_no_message() {
        assert_eq!(
            NOTICE_LINE,
            "duplex-chat: you have mail; read it with bridge_receive. Reply only when needed using bridge_send."
        );
        assert!(
            !NOTICE_LINE.chars().any(|c| c.is_ascii_digit()),
            "no session, message or conversation id"
        );
        assert!(NOTICE_LINE.contains("bridge_receive"));
    }

    #[test]
    fn the_line_carries_only_ids_and_the_kind() {
        assert_eq!(
            wake_line("s1", "m1", "group"),
            "[duplex-chat] You've got mail for session s1: message m1 is waiting in a group \
             conversation. Read it with the duplex tool bridge_receive. Reply only when needed using bridge_send."
        );
    }
}
