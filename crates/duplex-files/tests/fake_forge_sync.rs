//! `duplex files` against a fake forge on a local port: the tree it writes, conditional listing,
//! write-back once through the ledger and the marker, `.error` files, the rate limit, and that
//! nothing outside the configured repositories is asked for or written.

#[path = "common/fake_forge.rs"]
mod fake_forge;

use duplex_files::config::Config;
use duplex_files::store;
use duplex_files::sync::{Engine, Report};
use fake_forge::{BASE, FakeForge, Flavor};
use serde_json::{Value, json};
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const TOKEN: &str = "fake-forge-token-6a1f0c";

thread_local! {
    // The engine's clock, per test thread; the fake's own clock starts at BASE too.
    static NOW: Cell<u64> = const { Cell::new(BASE) };
}

fn clock() -> u64 {
    NOW.with(Cell::get)
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("duplex-files-it-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn root(&self) -> PathBuf {
        self.0.join("tree")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Run {
    engine: Engine,
    log: Arc<Mutex<Vec<String>>>,
}

impl Run {
    fn pass(&mut self) -> Report {
        self.engine.pass()
    }
}

/// An engine for one provider of `flavor` at the fake, with the repository entries given.
fn engine(
    scratch: &Scratch,
    forge: &FakeForge,
    flavor: Flavor,
    write: bool,
    repos: Value,
    notices: Option<Value>,
) -> Run {
    let token_file = scratch.0.join("token");
    std::fs::write(&token_file, format!("{TOKEN}\n")).unwrap();
    let kind = match flavor {
        Flavor::Github => "github",
        Flavor::Gitea => "forgejo",
    };
    let mut config = json!({
        "root": scratch.root(),
        "interval_secs": 10,
        "providers": [{
            "name": "forge",
            "kind": kind,
            "api_url": forge.url,
            "token_file": token_file,
            "write": write,
            "repos": repos,
        }],
    });
    if let Some(notices) = notices {
        config["notices"] = notices;
    }
    let path = scratch.0.join("files.json");
    std::fs::write(&path, config.to_string()).unwrap();
    let config = Config::load(&path).unwrap();
    let log = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&log);
    let engine = Engine::new(
        config,
        Box::new(move |line: &str| sink.lock().unwrap().push(line.to_owned())),
        clock,
    )
    .unwrap();
    Run { engine, log }
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn changes(root: &Path) -> Vec<Value> {
    std::fs::read_to_string(root.join(store::CHANGES))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn ledger(root: &Path) -> Vec<Value> {
    std::fs::read_to_string(root.join(store::STATE_DIR).join("ledger.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

/// Every file under `dir`, recursively.
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(files_under(&path));
        } else {
            out.push(path);
        }
    }
    out.sort();
    out
}

#[test]
fn the_tree_mirrors_issues_and_pulls_and_an_unchanged_listing_is_a_304() {
    let scratch = Scratch::new("mirror");
    let forge = FakeForge::start(Flavor::Github);
    {
        let mut world = forge.world();
        world.add("acme/app", 1, "First issue", false);
        world.add("acme/app", 2, "A pull request", true);
        world.add("acme/app", 3, "Third", false);
        world.comment("acme/app", 1, "reviewer", "A comment\nover two lines");
        world.add("acme/other", 1, "Not configured", false);
    }
    // A file in a repository the config does not name is never read or sent.
    let stray = scratch.root().join("forge/acme/other/issues/new/x.md");
    std::fs::create_dir_all(stray.parent().unwrap()).unwrap();
    std::fs::write(&stray, "# Not mine\n").unwrap();
    let mut run = engine(
        &scratch,
        &forge,
        Flavor::Github,
        false,
        json!([{"repo": "acme/app"}]),
        None,
    );
    let report = run.pass();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.written, 3);
    let root = scratch.root();
    let issue = read(&root.join("forge/acme/app/issues/1.md"));
    assert!(issue.starts_with("---\nprovider: \"forge\"\nrepo: \"acme/app\"\nkind: issue\nnumber: 1\ntitle: \"First issue\"\nstate: \"open\"\nlabels: []\n"), "{issue}");
    assert!(issue.contains("\n# First issue\n\nBody of 1\n"), "{issue}");
    assert!(issue.contains("\n## Comments\n\n### reviewer, "), "{issue}");
    assert!(issue.contains("A comment\nover two lines\n"), "{issue}");
    let pull = read(&root.join("forge/acme/app/pulls/2.md"));
    assert!(pull.contains("kind: pull\n"), "{pull}");
    assert!(
        pull.contains(
            "head: \"feature/2\"\nbase: \"main\"\nadditions: 3\ndeletions: 1\nchanged_files: 1\n"
        ),
        "{pull}"
    );
    assert!(
        pull.contains("| `src/lib.rs` | modified | 3 | 1 |"),
        "{pull}"
    );
    assert!(!root.join("forge/acme/app/issues/2.md").exists());
    let logged = changes(&root);
    assert!(logged.iter().all(|c| c["change"] == "created"));
    let mut paths: Vec<&str> = logged.iter().map(|c| c["path"].as_str().unwrap()).collect();
    paths.sort_unstable();
    assert_eq!(
        paths,
        [
            "forge/acme/app/issues/1.md",
            "forge/acme/app/issues/3.md",
            "forge/acme/app/pulls/2.md"
        ]
    );

    let before = forge.world().seen.len();
    let report = run.pass();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.written, 0);
    let report = run.pass();
    assert_eq!(report.written, 0);
    let world = forge.world();
    let last = world.seen.last().unwrap();
    assert_eq!(
        (last.method.as_str(), last.status),
        ("GET", 304),
        "{:?}",
        &world.seen[before..]
    );
    assert!(
        world
            .seen
            .iter()
            .all(|s| s.path.starts_with("/repos/acme/app/")),
        "{:?}",
        world.seen
    );
    assert!(
        world
            .seen
            .iter()
            .all(|s| s.auth.as_deref() == Some(&*format!("Bearer {TOKEN}")))
    );
    assert_eq!(read(&stray), "# Not mine\n");
    assert!(!root.join("forge/acme/other/issues/new/x.md.error").exists());
}

#[test]
fn a_remote_comment_rewrites_only_its_item_logs_what_changed_and_queues_a_notice() {
    let scratch = Scratch::new("remote");
    let forge = FakeForge::start(Flavor::Github);
    {
        let mut world = forge.world();
        world.add("acme/app", 1, "Crash on start", false);
        world.add("acme/app", 2, "Unrelated", false);
    }
    std::fs::write(scratch.0.join("service-token"), "svc").unwrap();
    // No broker answers on this address, so the notice waits in the outbox.
    let notices = json!({"broker_url": "http://127.0.0.1:9", "service": "files", "token_file": scratch.0.join("service-token")});
    let mut run = engine(
        &scratch,
        &forge,
        Flavor::Github,
        false,
        json!([{"repo": "acme/app", "notify": ["builder"]}]),
        Some(notices),
    );
    assert!(run.pass().errors.is_empty());
    let state = |root: &Path| -> Value {
        serde_json::from_str(&read(&root.join(store::STATE_DIR).join("state.json"))).unwrap()
    };
    assert_eq!(
        state(&scratch.root())["outbox"],
        json!([]),
        "the first import sends no notices"
    );
    let untouched = std::fs::metadata(scratch.root().join("forge/acme/app/issues/2.md"))
        .unwrap()
        .modified()
        .unwrap();
    forge
        .world()
        .comment("acme/app", 1, "lewis", "Still crashes");
    let report = run.pass();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.written, 1);
    let issue = read(&scratch.root().join("forge/acme/app/issues/1.md"));
    assert!(
        issue.contains("comments: 1\n") && issue.contains("Still crashes"),
        "{issue}"
    );
    assert_eq!(
        std::fs::metadata(scratch.root().join("forge/acme/app/issues/2.md"))
            .unwrap()
            .modified()
            .unwrap(),
        untouched
    );
    let last = changes(&scratch.root()).pop().unwrap();
    assert_eq!(last["change"], "updated");
    assert_eq!(last["fields"], json!(["comments"]));
    assert_eq!(last["number"], 1);
    let outbox = state(&scratch.root())["outbox"].clone();
    assert_eq!(outbox.as_array().unwrap().len(), 1, "{outbox}");
    assert_eq!(outbox[0]["to"], "builder");
    assert_eq!(
        outbox[0]["text"],
        "forge/acme/app issue 1: 1 new comment, the latest by lewis. \"Crash on start\". File forge/acme/app/issues/1.md"
    );
    drop(run);
    let _ = std::fs::remove_file(scratch.0.join("service-token"));
}

fn gitea_world(forge: &FakeForge) {
    let mut world = forge.world();
    world.add("acme/app", 1, "Existing", false);
    world.labels.insert(
        "acme/app".to_owned(),
        vec![
            (11, "bug".to_owned()),
            (12, "ci".to_owned()),
            (13, "triaged".to_owned()),
        ],
    );
}

#[test]
fn write_back_opens_an_issue_posts_a_comment_and_sets_state_and_labels_each_once() {
    let scratch = Scratch::new("write");
    let forge = FakeForge::start(Flavor::Gitea);
    gitea_world(&forge);
    let mut run = engine(
        &scratch,
        &forge,
        Flavor::Gitea,
        true,
        json!([{"repo": "acme/app", "write": true}]),
        None,
    );
    assert!(run.pass().errors.is_empty());
    let dir = scratch.root().join("forge/acme/app");
    assert!(read(&dir.join("issues/1.md")).contains("write: true\n"));

    std::fs::create_dir_all(dir.join("issues/new")).unwrap();
    std::fs::write(
        dir.join("issues/new/ci-fails.md"),
        "---\ntitle: CI fails on main\nlabels: [ci, bug]\n---\n\nThe build breaks.\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("issues/1.comments/new")).unwrap();
    std::fs::write(
        dir.join("issues/1.comments/new/reply.md"),
        "Seen it too.\r\n",
    )
    .unwrap();
    let report = run.pass();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.sent, 2);
    {
        let world = forge.world();
        let made = world.item("acme/app", 2);
        assert_eq!(made.title, "CI fails on main");
        assert_eq!(made.labels, ["bug", "ci"]);
        assert!(
            made.body
                .starts_with("The build breaks.\n\n<!-- duplex-files:"),
            "{}",
            made.body
        );
        let comment = &world.item("acme/app", 1).comments[0];
        assert!(
            comment
                .body
                .starts_with("Seen it too.\n\n<!-- duplex-files:"),
            "{}",
            comment.body
        );
    }
    assert!(
        !dir.join("issues/new/ci-fails.md").exists(),
        "the file is replaced by the issue's own"
    );
    let opened = read(&dir.join("issues/2.md"));
    assert!(
        opened.contains("title: \"CI fails on main\"\n")
            && opened.contains("labels: [\"bug\",\"ci\"]\n"),
        "{opened}"
    );
    assert!(!dir.join("issues/1.comments/new/reply.md").exists());
    assert!(read(&dir.join("issues/1.md")).contains("Seen it too."));

    // A front matter edit: close issue 1 and set its labels, in the block list form.
    let text = read(&dir.join("issues/1.md"))
        .replace("state: \"open\"\n", "state: closed\n")
        .replace("labels: []\n", "labels:\n  - triaged\n");
    std::fs::write(dir.join("issues/1.md"), text).unwrap();
    let report = run.pass();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.sent, 1);
    {
        let world = forge.world();
        let item = world.item("acme/app", 1);
        assert_eq!(
            (item.state.as_str(), item.labels.clone()),
            ("closed", vec!["triaged".to_owned()])
        );
        assert_eq!(world.count("PATCH", "/issues/1"), 1);
        assert_eq!(world.count("PUT", "/issues/1/labels"), 1);
    }
    let rewritten = read(&dir.join("issues/1.md"));
    assert!(
        rewritten.contains("state: \"closed\"\nlabels: [\"triaged\"]\n"),
        "{rewritten}"
    );

    // Nothing is sent twice: another pass posts and patches nothing.
    let report = run.pass();
    assert_eq!(report.sent, 0);
    let world = forge.world();
    assert_eq!(world.count("POST", "/issues"), 1);
    assert_eq!(world.count("POST", "/issues/1/comments"), 1);
    assert_eq!(world.count("PATCH", "/issues/1"), 1);
    assert!(
        world
            .seen
            .iter()
            .all(|s| s.auth.as_deref() == Some(&*format!("token {TOKEN}")))
    );
    drop(world);
    let states: Vec<String> = ledger(&scratch.root())
        .iter()
        .map(|e| e["state"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        states,
        ["pending", "done", "pending", "done", "pending", "done"]
    );
    let written: Vec<Value> = changes(&scratch.root())
        .into_iter()
        .filter(|c| c["change"] != "created")
        .collect();
    let names: Vec<&str> = written
        .iter()
        .map(|c| c["change"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["opened", "commented", "edited"]);
    // The token is in no file the sync wrote, and in no line it logged. The engine goes first: it
    // holds the tree's lock file, which Windows will not let another handle read.
    drop(run.engine);
    for file in files_under(&scratch.root()) {
        assert!(!read(&file).contains(TOKEN), "{}", file.display());
    }
    assert!(run.log.lock().unwrap().iter().all(|l| !l.contains(TOKEN)));
}

#[test]
fn a_crash_between_the_post_and_the_ledger_is_found_by_its_marker_and_never_posted_again() {
    let scratch = Scratch::new("crash");
    let forge = FakeForge::start(Flavor::Gitea);
    gitea_world(&forge);
    let mut run = engine(
        &scratch,
        &forge,
        Flavor::Gitea,
        true,
        json!([{"repo": "acme/app", "write": true}]),
        None,
    );
    assert!(run.pass().errors.is_empty());
    let dir = scratch.root().join("forge/acme/app");
    std::fs::create_dir_all(dir.join("issues/new")).unwrap();
    std::fs::write(
        dir.join("issues/new/lost.md"),
        "# Lost answer\n\nThe forge took it.\n",
    )
    .unwrap();
    // The forge applies the post and the connection closes before its answer: what the sync sees when
    // it dies after the post and before the ledger's `done`.
    forge.world().drop_next_post = true;
    let report = run.pass();
    assert_eq!(report.sent, 0);
    assert_eq!(report.errors.len(), 1, "{:?}", report.errors);
    assert!(dir.join("issues/new/lost.md").exists());
    let error = read(&dir.join("issues/new/lost.md.error"));
    assert!(error.contains("tried again on the next pass"), "{error}");
    assert_eq!(ledger(&scratch.root()).last().unwrap()["state"], "pending");
    assert_eq!(
        forge.world().repos["acme/app"].len(),
        2,
        "the forge has the issue"
    );

    // A new process on the same tree: the pending write is looked for by its marker, not posted again.
    drop(run);
    NOW.with(|now| now.set(now.get() + 11));
    let mut run = engine(
        &scratch,
        &forge,
        Flavor::Gitea,
        true,
        json!([{"repo": "acme/app", "write": true}]),
        None,
    );
    let report = run.pass();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.sent, 1);
    assert_eq!(forge.world().count("POST", "/issues"), 1);
    assert!(!dir.join("issues/new/lost.md").exists());
    assert!(!dir.join("issues/new/lost.md.error").exists());
    assert!(read(&dir.join("issues/2.md")).contains("# Lost answer"));
    let last = ledger(&scratch.root()).pop().unwrap();
    assert_eq!(
        (last["state"].as_str(), last["number"].as_u64()),
        (Some("done"), Some(2))
    );

    // The same for a comment.
    std::fs::create_dir_all(dir.join("issues/2.comments/new")).unwrap();
    std::fs::write(dir.join("issues/2.comments/new/c.md"), "Once only.\n").unwrap();
    forge.world().drop_next_post = true;
    assert_eq!(run.pass().sent, 0);
    // No answer is a fault a later try may not repeat: the provider waits one interval first.
    assert_eq!(run.pass().sent, 0);
    assert_eq!(forge.world().count("POST", "/issues/2/comments"), 1);
    NOW.with(|now| now.set(now.get() + 11));
    assert_eq!(run.pass().sent, 1);
    let world = forge.world();
    assert_eq!(world.count("POST", "/issues/2/comments"), 1);
    assert_eq!(world.item("acme/app", 2).comments.len(), 1);
}

#[test]
fn with_write_back_off_nothing_is_sent_and_each_attempt_leaves_an_error() {
    let scratch = Scratch::new("off");
    let forge = FakeForge::start(Flavor::Github);
    forge.world().add("acme/app", 1, "Existing", false);
    // The repository asks for write-back, the provider does not: it stays off.
    let mut run = engine(
        &scratch,
        &forge,
        Flavor::Github,
        false,
        json!([{"repo": "acme/app", "write": true}]),
        None,
    );
    assert!(run.pass().errors.is_empty());
    let dir = scratch.root().join("forge/acme/app");
    let original = read(&dir.join("issues/1.md"));
    assert!(original.contains("write: false\n"));
    std::fs::create_dir_all(dir.join("issues/new")).unwrap();
    std::fs::write(dir.join("issues/new/x.md"), "# New\n").unwrap();
    std::fs::write(
        dir.join("issues/1.md"),
        original.replace("state: \"open\"", "state: closed"),
    )
    .unwrap();
    let report = run.pass();
    assert_eq!(report.sent, 0);
    assert!(
        read(&dir.join("issues/new/x.md.error")).contains("write-back is off for forge/acme/app")
    );
    assert!(read(&dir.join("issues/1.md.error")).contains("written again from the forge"));
    assert_eq!(
        read(&dir.join("issues/1.md")),
        original,
        "the edit is replaced by the forge's state"
    );
    assert!(
        dir.join("issues/new/x.md").exists(),
        "the agent's file is left for it"
    );
    let world = forge.world();
    assert!(
        world.seen.iter().all(|s| s.method == "GET"),
        "{:?}",
        world.seen
    );
    assert!(ledger(&scratch.root()).is_empty());
}

#[test]
fn a_refused_write_leaves_an_error_and_is_tried_again_only_when_the_error_is_removed() {
    let scratch = Scratch::new("refused");
    let forge = FakeForge::start(Flavor::Gitea);
    gitea_world(&forge);
    let mut run = engine(
        &scratch,
        &forge,
        Flavor::Gitea,
        true,
        json!([{"repo": "acme/app", "write": true}]),
        None,
    );
    assert!(run.pass().errors.is_empty());
    let dir = scratch.root().join("forge/acme/app");
    std::fs::create_dir_all(dir.join("issues/new")).unwrap();
    std::fs::write(
        dir.join("issues/new/x.md"),
        "---\ntitle: Needs a label\nlabels: [wontfix]\n---\nText\n",
    )
    .unwrap();
    let report = run.pass();
    assert_eq!(report.sent, 0);
    let error = read(&dir.join("issues/new/x.md.error"));
    assert!(
        error.contains("acme/app has no label \"wontfix\""),
        "{error}"
    );
    assert!(
        error.contains("not tried again until the file changes"),
        "{error}"
    );
    let asked = forge.world().seen.len();
    run.pass();
    assert_eq!(
        forge.world().count("GET", "/labels"),
        1,
        "not tried again while the error stands"
    );
    assert!(forge.world().seen.len() > asked);
    // The label is made at the forge, and the error removed: the same file is tried again.
    forge
        .world()
        .labels
        .get_mut("acme/app")
        .unwrap()
        .push((14, "wontfix".to_owned()));
    std::fs::remove_file(dir.join("issues/new/x.md.error")).unwrap();
    let report = run.pass();
    assert_eq!(report.sent, 1, "{:?}", report.errors);
    assert_eq!(forge.world().item("acme/app", 2).labels, ["wontfix"]);
}

#[test]
fn a_spent_rate_limit_stops_the_pass_and_a_later_pass_resumes_where_it_stopped() {
    let scratch = Scratch::new("limit");
    let forge = FakeForge::start(Flavor::Github);
    {
        let mut world = forge.world();
        for n in 1..=4 {
            world.add("acme/app", n, &format!("Item {n}"), false);
            world.comment(
                "acme/app",
                n,
                "someone",
                "a comment, so each item costs a request",
            );
        }
        // Two listing pages, then one item's comments, then the limit is spent.
        world.remaining = Some(3);
        world.reset_at = BASE + 3600;
    }
    let mut run = engine(
        &scratch,
        &forge,
        Flavor::Github,
        false,
        json!([{"repo": "acme/app"}]),
        None,
    );
    let report = run.pass();
    assert_eq!(report.rate_limited.len(), 1, "{report:?}");
    assert_eq!(report.rate_limited[0].1, BASE + 3600);
    let written = report.written;
    assert!(written < 4, "{report:?}");
    let asked = forge.world().seen.len();
    // Before the reset nothing is asked.
    let report = run.pass();
    assert_eq!(report.written, 0);
    assert_eq!(
        forge.world().seen.len(),
        asked,
        "no request while the limit is spent"
    );
    // After the reset the pass finishes the items it had not written, and only those.
    forge.world().remaining = None;
    NOW.with(|now| now.set(BASE + 3601));
    let report = run.pass();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.written, 4 - written);
    for n in 1..=4 {
        assert!(
            scratch
                .root()
                .join(format!("forge/acme/app/issues/{n}.md"))
                .is_file()
        );
    }
    let created = changes(&scratch.root())
        .iter()
        .filter(|c| c["change"] == "created")
        .count();
    assert_eq!(created, 4);
}

#[test]
fn a_deleted_mirror_file_is_written_again() {
    let scratch = Scratch::new("deleted");
    let forge = FakeForge::start(Flavor::Github);
    forge.world().add("acme/app", 5, "Keep me", false);
    let mut run = engine(
        &scratch,
        &forge,
        Flavor::Github,
        false,
        json!([{"repo": "acme/app"}]),
        None,
    );
    assert!(run.pass().errors.is_empty());
    let path = scratch.root().join("forge/acme/app/issues/5.md");
    let original = read(&path);
    std::fs::remove_file(&path).unwrap();
    let report = run.pass();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(read(&path), original);
    assert_eq!(
        changes(&scratch.root()).pop().unwrap()["change"],
        "restored"
    );
}

#[cfg(unix)]
#[test]
fn a_link_under_new_is_never_followed_or_sent() {
    let scratch = Scratch::new("link");
    let forge = FakeForge::start(Flavor::Gitea);
    gitea_world(&forge);
    let mut run = engine(
        &scratch,
        &forge,
        Flavor::Gitea,
        true,
        json!([{"repo": "acme/app", "write": true}]),
        None,
    );
    assert!(run.pass().errors.is_empty());
    let outside = scratch.0.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret.md"), "# Outside the tree\n").unwrap();
    let dir = scratch.root().join("forge/acme/app/issues");
    std::os::unix::fs::symlink(&outside, dir.join("new")).unwrap();
    std::fs::create_dir_all(dir.join("1.comments/new")).unwrap();
    std::os::unix::fs::symlink(outside.join("secret.md"), dir.join("1.comments/new/c.md")).unwrap();
    let report = run.pass();
    assert_eq!(report.sent, 0);
    let world = forge.world();
    assert!(
        world.seen.iter().all(|s| s.method == "GET"),
        "{:?}",
        world.seen
    );
}
