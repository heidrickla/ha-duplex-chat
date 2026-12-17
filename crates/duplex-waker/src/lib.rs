//! The duplex waker: polls the broker for wake requests and starts the closed Claude
//! session or Codex thread each one names, so a queued broker message reaches it.
#![cfg(any(windows, target_os = "linux"))]

pub mod broker;
pub mod config;
pub mod launch;
pub mod log;
pub mod machine;
pub mod registry;
pub mod spawn;
pub mod waker;
