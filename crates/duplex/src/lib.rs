//! The `duplex` adapter: joins a Claude Code session or a Codex task to a duplex broker.

pub mod adapter;
pub mod antigravity;
pub mod cap;
mod casefold;
pub mod compat;
pub mod config;
pub mod connect;
pub mod flow;
#[cfg(target_os = "linux")]
pub mod gui;
pub mod identity;
pub mod log;
pub mod mcp;
pub mod opencode;
pub mod owner;
pub mod paging;
pub mod policy;
pub mod redact;
pub mod runtime;
pub mod settings;
pub mod setup;
pub mod watch;
