//! Single-use invocation receipts: issued by the hook, consumed by the server.
//! A receipt lives in `<state>/pending/<nonce>` until an atomic rename moves it to
//! `<state>/consumed/<nonce>`; a second rename finds nothing, which is a replay.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::parse_uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Receipt {
    pub nonce: String,
    pub conversation_id: String,
    pub server: String,
    pub tool: String,
    pub digest: String,
    pub expires_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// No injected context: the hook did not run, or its overwrite did not reach the server.
    NoContext,
    Malformed(&'static str),
    Unknown,
    Replayed,
    Expired,
    ConversationMismatch,
    ToolMismatch,
    ArgsMismatch,
}

impl Refusal {
    pub fn code(&self) -> &'static str {
        match self {
            Self::NoContext => "no_context",
            Self::Malformed(_) => "malformed_context",
            Self::Unknown => "unknown_receipt",
            Self::Replayed => "replayed",
            Self::Expired => "expired",
            Self::ConversationMismatch => "conversation_mismatch",
            Self::ToolMismatch => "tool_mismatch",
            Self::ArgsMismatch => "args_mismatch",
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// SHA-256 of the business arguments after sorting every object, so the hook
/// and server agree even when the host changes object key order.
pub fn digest(args: &Map<String, Value>) -> String {
    let mut canonical = Value::Object(args.clone());
    canonical.sort_all_objects();
    hex(&Sha256::digest(canonical.to_string().as_bytes()))
}

fn random_nonce() -> io::Result<String> {
    let mut buf = [0u8; 16];
    File::open("/dev/urandom")?.read_exact(&mut buf)?;
    Ok(hex(&buf))
}

fn is_nonce(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

fn private_dir(p: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(p)
}

pub fn issue(
    state: &Path,
    conversation_id: &str,
    server: &str,
    tool: &str,
    digest: &str,
    now: u64,
    ttl: u64,
) -> io::Result<Receipt> {
    let pending = state.join("pending");
    private_dir(&pending)?;
    private_dir(&state.join("consumed"))?;
    let r = Receipt {
        nonce: random_nonce()?,
        conversation_id: conversation_id.to_owned(),
        server: server.to_owned(),
        tool: tool.to_owned(),
        digest: digest.to_owned(),
        expires_at: now + ttl,
    };
    let body = json!({
        "nonce": r.nonce, "conversation_id": r.conversation_id, "server": r.server,
        "tool": r.tool, "digest": r.digest, "expires_at": r.expires_at,
    });
    let tmp = pending.join(format!(".tmp-{}", r.nonce));
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    f.write_all(body.to_string().as_bytes())?;
    f.sync_all()?;
    fs::rename(&tmp, pending.join(&r.nonce))?;
    Ok(r)
}

fn read_receipt(path: &Path) -> Option<Receipt> {
    let v: Value = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    let s = |k: &str| v.get(k)?.as_str().map(str::to_owned);
    Some(Receipt {
        nonce: s("nonce")?,
        conversation_id: s("conversation_id")?,
        server: s("server")?,
        tool: s("tool")?,
        digest: s("digest")?,
        expires_at: v.get("expires_at")?.as_u64()?,
    })
}

/// Check an injected context against its receipt and burn the receipt. The receipt is
/// consumed before the comparison, so a mismatched attempt also spends it.
pub fn consume(
    state: &Path,
    context: Option<&Value>,
    server: &str,
    tool: &str,
    business: &Map<String, Value>,
    now: u64,
) -> Result<Receipt, Refusal> {
    let ctx = context.ok_or(Refusal::NoContext)?;
    let obj = ctx
        .as_object()
        .ok_or(Refusal::Malformed("context is not an object"))?;
    if obj.len() != 2 {
        return Err(Refusal::Malformed(
            "context must hold exactly conversation_id and nonce",
        ));
    }
    let conv = obj
        .get("conversation_id")
        .and_then(Value::as_str)
        .and_then(parse_uuid)
        .ok_or(Refusal::Malformed("conversation_id is not a UUID"))?;
    let nonce = obj
        .get("nonce")
        .and_then(Value::as_str)
        .filter(|n| is_nonce(n))
        .ok_or(Refusal::Malformed("nonce is not 32 lowercase hex"))?;
    let pending = state.join("pending").join(nonce);
    let consumed = state.join("consumed").join(nonce);
    if let Err(e) = fs::rename(&pending, &consumed) {
        return Err(
            if e.kind() == io::ErrorKind::NotFound && consumed.exists() {
                Refusal::Replayed
            } else {
                Refusal::Unknown
            },
        );
    }
    let r = read_receipt(&consumed).ok_or(Refusal::Unknown)?;
    if r.conversation_id != conv {
        return Err(Refusal::ConversationMismatch);
    }
    if r.server != server || r.tool != tool {
        return Err(Refusal::ToolMismatch);
    }
    if r.digest != digest(business) {
        return Err(Refusal::ArgsMismatch);
    }
    if now > r.expires_at {
        return Err(Refusal::Expired);
    }
    Ok(r)
}
