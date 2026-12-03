#![cfg(target_os = "linux")]

use duplex_adapter::gui::{
    self, CONTEXT_KEY, SERVER,
    hook::{Guard, decide},
    receipt::{self, Refusal},
};
use duplex_adapter::mcp::{
    self,
    tools::{Server, tools},
};
use serde_json::{Map, Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

fn fixture() -> (PathBuf, Guard) {
    let root = std::env::temp_dir().join(format!(
        "duplex-gui-{}-{}-{}",
        std::process::id(),
        gui::now_secs(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let workspace = root.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let guard = Guard {
        server: SERVER.into(),
        workspace,
        state: root.join("state"),
        ttl_secs: 120,
    };
    (root, guard)
}

fn call(guard: &Guard, conversation: &str, name: &str, args: Value, now: u64) -> Value {
    let input = json!({
        "conversationId": conversation,
        "workspacePaths": [guard.workspace.display().to_string()],
        "toolCall": {"name": name, "args": args},
    });
    decide(input.to_string().as_bytes(), guard, now).output
}

#[test]
fn two_gui_conversations_have_distinct_single_use_identities_on_lazy_and_eager_paths() {
    let (root, guard) = fixture();
    let a = "0063b1c0-7632-447f-aacf-6cdd6fa58a39";
    let b = "0abcfb30-53e4-4f3e-aa29-27e7775796cb";
    for conversation in [a, b] {
        let lazy = call(
            &guard,
            conversation,
            "call_mcp_tool",
            json!({
                "ServerName": SERVER, "ToolName": "bridge_status", "Arguments": {}
            }),
            100,
        );
        assert_eq!(lazy["decision"], "allow");
        let context = &lazy["overwrite"]["Arguments"][CONTEXT_KEY];
        let business = Map::new();
        let receipt = receipt::consume(
            &guard.state,
            Some(context),
            SERVER,
            "bridge_status",
            &business,
            101,
        )
        .unwrap();
        assert_eq!(receipt.conversation_id, conversation);
        assert_eq!(
            receipt::consume(
                &guard.state,
                Some(context),
                SERVER,
                "bridge_status",
                &business,
                101
            ),
            Err(Refusal::Replayed)
        );

        let eager = call(
            &guard,
            conversation,
            "mcp_duplex_gui_bridge_status",
            json!({
                "toolSummary": "display only"
            }),
            100,
        );
        assert_eq!(eager["decision"], "allow");
        let context = &eager["overwrite"][CONTEXT_KEY];
        let receipt = receipt::consume(
            &guard.state,
            Some(context),
            SERVER,
            "bridge_status",
            &business,
            101,
        )
        .unwrap();
        assert_eq!(receipt.conversation_id, conversation);
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn eager_receipt_ignores_display_summary_and_json_object_order() {
    let (root, guard) = fixture();
    let conversation = "0063b1c0-7632-447f-aacf-6cdd6fa58a39";
    let eager = call(
        &guard,
        conversation,
        "mcp_duplex_gui_bridge_send",
        json!({
            "toolSummary": "display only",
            "recipient": "A",
            "text": "hello",
            "mode": "auto",
            "metadata": {"z": 1, "a": ["first", "second"]}
        }),
        100,
    );
    assert_eq!(eager["decision"], "allow");
    let context = &eager["overwrite"][CONTEXT_KEY];
    let server_args = serde_json::from_str::<Value>(
        r#"{"mode":"auto","metadata":{"a":["first","second"],"z":1},"text":"hello","recipient":"A"}"#,
    )
    .unwrap();
    receipt::consume(
        &guard.state,
        Some(context),
        SERVER,
        "bridge_send",
        server_args.as_object().unwrap(),
        101,
    )
    .expect("MCP business arguments match the eager hook input");

    let reordered = serde_json::from_str::<Value>(
        r#"{"metadata":{"z":1,"a":["first","second"]},"recipient":"A","text":"hello","mode":"auto"}"#,
    )
    .unwrap();
    assert_eq!(
        receipt::digest(server_args.as_object().unwrap()),
        receipt::digest(reordered.as_object().unwrap())
    );
    let changed_array = serde_json::from_str::<Value>(
        r#"{"mode":"auto","metadata":{"a":["second","first"],"z":1},"text":"hello","recipient":"A"}"#,
    )
    .unwrap();
    assert_ne!(
        receipt::digest(server_args.as_object().unwrap()),
        receipt::digest(changed_array.as_object().unwrap())
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn forged_absent_expired_and_changed_contexts_cannot_reach_a_broker() {
    let (root, guard) = fixture();
    let conversation = "0063b1c0-7632-447f-aacf-6cdd6fa58a39";
    let spoofed = call(
        &guard,
        conversation,
        "call_mcp_tool",
        json!({
            "ServerName": SERVER, "ToolName": "bridge_status",
            "Arguments": {"_gui_context": {"conversation_id": conversation, "nonce": "0".repeat(32)}}
        }),
        100,
    );
    assert_eq!(spoofed["decision"], "deny");

    let lazy = call(
        &guard,
        conversation,
        "call_mcp_tool",
        json!({
            "ServerName": SERVER, "ToolName": "bridge_status", "Arguments": {}
        }),
        100,
    );
    let context = &lazy["overwrite"]["Arguments"][CONTEXT_KEY];
    assert_eq!(
        receipt::consume(
            &guard.state,
            None,
            SERVER,
            "bridge_status",
            &Map::new(),
            101
        ),
        Err(Refusal::NoContext)
    );
    assert_eq!(
        receipt::consume(
            &guard.state,
            Some(context),
            SERVER,
            "bridge_status",
            &Map::new(),
            221
        ),
        Err(Refusal::Expired)
    );

    let server = Server::new(json!({
        "host": "antigravity-gui", "workspace": guard.workspace.display().to_string(),
        "state": guard.state.display().to_string(),
    }));
    let response = mcp::handle(
        &server,
        &tools(),
        &json!({
            "id": 1, "method": "tools/call", "params": {"name": "bridge_status", "arguments": {}}
        }),
    )
    .unwrap();
    assert_eq!(response["result"]["isError"], true);
    assert!(
        response["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("no_context")
    );
    assert!(server.current().is_none());

    // The MCP handler must spend and reject an expired receipt before it can
    // create an adapter. A repeated invocation cannot use the spent receipt.
    let expired_receipt = receipt::issue(
        &guard.state,
        conversation,
        SERVER,
        "bridge_status",
        &receipt::digest(&Map::new()),
        100,
        120,
    )
    .unwrap();
    let expired_context = json!({"conversation_id": conversation, "nonce": expired_receipt.nonce});
    let expired = mcp::handle(
        &server,
        &tools(),
        &json!({
            "id": 2, "method": "tools/call", "params": {"name": "bridge_status", "arguments": {
                CONTEXT_KEY: expired_context
            }}
        }),
    )
    .unwrap();
    assert_eq!(expired["result"]["isError"], true);
    assert!(
        expired["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("expired")
    );
    let replay = mcp::handle(
        &server,
        &tools(),
        &json!({
            "id": 3, "method": "tools/call", "params": {"name": "bridge_status", "arguments": {
                CONTEXT_KEY: expired_context
            }}
        }),
    )
    .unwrap();
    assert!(
        replay["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("replayed")
    );
    assert!(server.current().is_none());

    let mut output = Vec::new();
    mcp::serve(
        &server,
        json!({"id": 4, "method": "tools/list"})
            .to_string()
            .as_bytes(),
        &mut output,
    )
    .unwrap();
    let listed: Value = serde_json::from_slice(&output).unwrap();
    let names: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert!(names.contains(&"bridge_receive"));
    assert!(!names.contains(&"bridge_register"));
    std::fs::remove_dir_all(root).unwrap();
}
