//! The PreToolUse handler. It reads metadata only (conversationId, workspacePaths,
//! toolCall); it never opens transcriptPath or artifacts. Its decision is only ever
//! `allow` (defer to native policy) or `deny`: it never emits `auto_approve` or any
//! other decision that would widen what the user's own permission settings allow.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use super::receipt::{self, digest};
use super::{CONTEXT_KEY, TOOLS, parse_uuid};

pub struct Guard {
    /// The MCP server name this hook guards, as written in mcp_config.json.
    pub server: String,
    /// The workspace in which this MCP server may accept calls.
    pub workspace: PathBuf,
    pub state: PathBuf,
    pub ttl_secs: u64,
}

pub struct Outcome {
    /// What the hook prints on stdout.
    pub output: Value,
    /// Metadata-only record for `<state>/hook.jsonl`: names and decisions, no argument values.
    pub log: Value,
}

enum Route {
    Lazy,
    Eager,
}

fn allow() -> Value {
    json!({"decision": "allow"})
}

fn deny(reason: &str) -> Value {
    json!({"decision": "deny", "reason": format!("duplex GUI guard: {reason}")})
}

fn workspace_matches(paths: Option<&Value>, want: &Path) -> bool {
    let want = want.to_string_lossy();
    let want = want.trim_end_matches('/');
    paths.and_then(Value::as_array).is_some_and(|a| {
        a.iter().filter_map(Value::as_str).any(|p| {
            let p = p.strip_prefix("file://").unwrap_or(p).trim_end_matches('/');
            p == want
        })
    })
}

pub fn decide(raw: &[u8], g: &Guard, now: u64) -> Outcome {
    let mut log = json!({"ts": now, "pid": std::process::id()});
    let output = decide_inner(raw, g, now, &mut log);
    log["decision"] = output["decision"].clone();
    if let Some(r) = output.get("reason") {
        log["reason"] = r.clone();
    }
    Outcome { output, log }
}

fn decide_inner(raw: &[u8], g: &Guard, now: u64, log: &mut Value) -> Value {
    let Ok(Value::Object(input)) = serde_json::from_slice::<Value>(raw) else {
        return deny("hook input is not a JSON object");
    };
    let Some(call) = input.get("toolCall").and_then(Value::as_object) else {
        return deny("toolCall missing");
    };
    let Some(name) = call.get("name").and_then(Value::as_str) else {
        return deny("toolCall.name missing");
    };
    log["tool_call"] = json!(name);
    let Some(args) = call.get("args").and_then(Value::as_object) else {
        return deny("toolCall.args is not an object");
    };

    // Classify. Anything that is not this server's call passes with no overwrite.
    let eager_prefix = format!("mcp_{}_", g.server);
    let (route, tool, business, args_as_string) = if name == "call_mcp_tool" {
        let Some(server) = args.get("ServerName").and_then(Value::as_str) else {
            return deny("call_mcp_tool without a string ServerName");
        };
        if server != g.server {
            log["route"] = json!("pass");
            return allow();
        }
        let Some(tool) = args.get("ToolName").and_then(Value::as_str) else {
            return deny("call_mcp_tool without a string ToolName");
        };
        let (business, as_string) = match args.get("Arguments") {
            None | Some(Value::Null) => (Map::new(), false),
            Some(Value::Object(m)) => (m.clone(), false),
            Some(Value::String(s)) => match serde_json::from_str::<Value>(s) {
                Ok(Value::Object(m)) => (m, true),
                _ => return deny("Arguments string is not a JSON object"),
            },
            Some(_) => return deny("Arguments is not an object"),
        };
        (Route::Lazy, tool.to_owned(), business, as_string)
    } else if let Some(tool) = name
        .strip_prefix(&eager_prefix)
        .filter(|t| TOOLS.contains(t))
    {
        (Route::Eager, tool.to_owned(), args.clone(), false)
    } else {
        log["route"] = json!("pass");
        return allow();
    };
    // Antigravity adds a display-only summary to eager hook input. It is not
    // forwarded to the MCP server, so it must not affect the receipt digest.
    let mut business = business;
    if matches!(route, Route::Eager) {
        business.remove("toolSummary");
    }
    log["route"] = json!(match route {
        Route::Lazy => "lazy",
        Route::Eager => "eager",
    });
    log["tool"] = json!(tool);
    log["arg_keys"] = json!(business.keys().collect::<Vec<_>>());

    if !TOOLS.contains(&tool.as_str()) {
        return deny("unknown tool on the guarded server");
    }
    let Some(conv) = input
        .get("conversationId")
        .and_then(Value::as_str)
        .and_then(parse_uuid)
    else {
        return deny("conversationId missing or not a UUID");
    };
    log["conversation_id"] = json!(conv);
    let ws_ok = workspace_matches(input.get("workspacePaths"), &g.workspace);
    log["workspace_matched"] = json!(ws_ok);
    if !ws_ok {
        return deny("workspacePaths does not name the configured workspace");
    }
    if business.contains_key(CONTEXT_KEY) {
        return deny("caller supplied the reserved identity context");
    }

    let r = match receipt::issue(
        &g.state,
        &conv,
        &g.server,
        &tool,
        &digest(&business),
        now,
        g.ttl_secs,
    ) {
        Ok(r) => r,
        Err(_) => return deny("could not write the receipt"),
    };
    log["nonce"] = json!(r.nonce);
    let ctx = json!({"conversation_id": conv, "nonce": r.nonce});
    let overwrite = match route {
        Route::Lazy => {
            let mut a = business;
            a.insert(CONTEXT_KEY.into(), ctx);
            let a = Value::Object(a);
            // Overwrite is a shallow top-level merge, so the whole Arguments value is replaced,
            // in the same form (object or JSON string) the call carried.
            json!({"Arguments": if args_as_string { json!(a.to_string()) } else { a }})
        }
        Route::Eager => json!({ CONTEXT_KEY: ctx }),
    };
    json!({"decision": "allow", "overwrite": overwrite})
}
