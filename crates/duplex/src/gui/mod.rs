//! Identity receipts for the Antigravity App's shared MCP process.

pub mod hook;
pub mod receipt;

use std::time::{SystemTime, UNIX_EPOCH};

pub const CONTEXT_KEY: &str = "_gui_context";
pub const SERVER: &str = "duplex_gui";
pub const TOOLS: [&str; 14] = [
    "bridge_status",
    "bridge_receive",
    "bridge_send",
    "bridge_members",
    "bridge_message",
    "bridge_notices",
    "bridge_history",
    "bridge_task_delegate",
    "bridge_task_status",
    "bridge_task_cancel",
    "bridge_task_report",
    "bridge_task_ask",
    "bridge_task_answer",
    "bridge_task_withdraw",
];
pub const RECEIPT_TTL_SECS: u64 = 120;

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub fn parse_uuid(s: &str) -> Option<String> {
    let b = s.as_bytes();
    if b.len() != 36
        || b.iter().enumerate().any(|(i, c)| match i {
            8 | 13 | 18 | 23 => *c != b'-',
            _ => !c.is_ascii_hexdigit(),
        })
    {
        return None;
    }
    Some(s.to_ascii_lowercase())
}
