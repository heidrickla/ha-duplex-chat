//! A change at the forge reaches a subscribed session as a notice, through the real broker app from
//! this tree (`duplex_broker/src`) served on a local port, and the session reads it on demand as
//! `bridge_notices` does. Needs `DUPLEX_BROKER_PYTHON`, as `crates/duplex/tests/broker_it.rs` does.

#[path = "common/fake_forge.rs"]
mod fake_forge;
#[allow(dead_code)]
#[path = "../../duplex/tests/common/broker.rs"]
mod real_broker;

use duplex_files::config::Config;
use duplex_files::sync::Engine;
use fake_forge::{BASE, FakeForge, Flavor};
use real_broker::{ENROLL, Scratch, call, serve};
use serde_json::json;

fn clock() -> u64 {
    BASE
}

#[test]
#[ignore = "needs the real broker: DUPLEX_BROKER_PYTHON"]
fn a_changed_item_reaches_a_subscribed_session_as_a_notice_it_reads_on_demand() {
    let scratch = Scratch::new("files-notice");
    let served = serve(&scratch.0);
    let registered = call(
        "POST",
        &format!("{}/api/adapter/register", served.url),
        ENROLL,
        Some(json!({
            "provider": "codex", "native_id": "5f0c2a7e9b1d4c3a8e6f0a1b2c3d4e5f", "title": "files-watcher",
            "workspace": "w", "endpoint_ref": "e", "capabilities": {"receive_messages": "verified"},
        })),
    );
    let session_token = registered["token"].as_str().unwrap().to_owned();
    let forge = FakeForge::start(Flavor::Github);
    forge.world().add("acme/app", 1, "Crash on start", false);
    // The broker the test serves names one service, forge-queue, with this token.
    std::fs::write(scratch.0.join("service-token"), "it-service-fq\n").unwrap();
    let config = json!({
        "root": scratch.0.join("tree"),
        "providers": [{"name": "forge", "kind": "github", "api_url": forge.url,
                       "repos": [{"repo": "acme/app", "notify": ["files-watcher"]}]}],
        "notices": {"broker_url": served.url, "service": "forge-queue", "token_file": scratch.0.join("service-token")},
    });
    let path = scratch.0.join("files.json");
    std::fs::write(&path, config.to_string()).unwrap();
    let mut engine =
        Engine::new(Config::load(&path).unwrap(), Box::new(|_: &str| {}), clock).unwrap();

    let first = engine.pass();
    assert!(first.errors.is_empty(), "{:?}", first.errors);
    assert_eq!(first.notices, 0, "the first import sends none");
    forge
        .world()
        .comment("acme/app", 1, "lewis", "Still crashes");
    let second = engine.pass();
    assert!(second.errors.is_empty(), "{:?}", second.errors);
    assert_eq!(second.notices, 1);
    assert_eq!(engine.pass().notices, 0, "nothing new, nothing sent");

    let page = call(
        "GET",
        &format!("{}/api/adapter/notices/forge-queue", served.url),
        &session_token,
        None,
    );
    let notices = page["notices"].as_array().unwrap();
    assert_eq!(notices.len(), 1, "{page}");
    assert_eq!(
        notices[0]["text"],
        "[forge-queue status data] forge/acme/app issue 1: 1 new comment, the latest by lewis. \"Crash on start\". File forge/acme/app/issues/1.md"
    );
    assert_eq!(page["unread"], 0);
    drop(engine);
    drop(served);
}
