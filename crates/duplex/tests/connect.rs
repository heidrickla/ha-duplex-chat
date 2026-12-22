//! `duplex connect` and `duplex disconnect` on a home folder with settings people really have,
//! against a stand-in for the broker's `/connect/*` routes.

use duplex_adapter::connect::{Computer, connect, disconnect};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

const CLAUDE: &str = "{\n  \"numStartups\": 41,\n  \"tip\": \"half \\ud83d pair\",\n  \"mcpServers\": {\n    \"docs\": { \"type\": \"http\", \"url\": \"https://docs.test/mcp\" }\n  },\n  \"projects\": {\"/w\": {\"allowedTools\": []}}\n}\n";
const CODEX: &str = "# My Codex settings\r\nmodel = \"gpt-6\"   # the good one\r\n\r\n[mcp_servers.docs]\r\nurl = \"https://docs.test/mcp\"\r\n\r\n# the screen\r\n[tui]\r\ntheme = \"dark\"\r\n";
const GEMINI: &str =
    "{\n  // how I like it\n  \"theme\": \"x\",\n  \"mcpServers\": {} // none\n}\n";

#[derive(Default)]
struct Broker {
    codes: Vec<String>,
    alive: Vec<String>,
    made: usize,
    /// Every bearer token that arrived.
    seen: Vec<String>,
    /// Answers the check with a refusal: a connection that fails after the settings changed.
    refuse: bool,
    /// A file another program writes at that moment, and what it holds then.
    meanwhile: Option<(PathBuf, String)>,
    /// Never answers a claim: the person closes the window while it waits.
    hang: bool,
}

struct Served {
    url: String,
    broker: Arc<Mutex<Broker>>,
}

fn answer(broker: &Mutex<Broker>, stream: &mut TcpStream) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut first = String::new();
    reader.read_line(&mut first)?;
    let (mut token, mut length) = (String::new(), 0);
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 || line.trim().is_empty() {
            break;
        }
        let (name, value) = line.split_once(':').unwrap_or_default();
        match name.to_lowercase().as_str() {
            "authorization" => token = value.trim().trim_start_matches("Bearer ").to_owned(),
            "content-length" => length = value.trim().parse().unwrap_or(0),
            _ => {}
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    let mut b = broker.lock().unwrap();
    if !token.is_empty() {
        b.seen.push(token.clone());
    }
    if b.hang && first.contains("claim") {
        drop(b);
        std::thread::sleep(std::time::Duration::from_secs(30));
        return Ok(());
    }
    let known = b.alive.contains(&token);
    if first.contains("/connect/computer")
        && let Some((path, add)) = b.meanwhile.take()
    {
        let text = fs::read_to_string(&path)?;
        fs::write(path, text.replacen('{', &add, 1))?;
    }
    let (status, said) = match first.split(' ').nth(1).unwrap_or_default() {
        "/connect/claim" => {
            let body: Value = serde_json::from_slice(&body).unwrap_or_default();
            let code = body["code"].as_str().unwrap_or_default().to_owned();
            if let Some(at) = b.codes.iter().position(|c| *c == code) {
                b.codes.remove(at);
                b.made += 1;
                let token = format!("dcc_secret_{}", b.made);
                b.alive.push(token.clone());
                (201, json!({"name": "desk", "token": token}))
            } else {
                (403, json!({"detail": "This command was already used"}))
            }
        }
        "/connect/computer" if known && !b.refuse => (200, json!({"name": "desk"})),
        "/connect/release" if known => {
            b.alive.retain(|t| *t != token);
            (200, json!({"disconnected": "desk"}))
        }
        _ => (403, json!({"detail": "This computer's access has ended"})),
    };
    let said = said.to_string();
    write!(
        stream,
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{said}",
        said.len()
    )
}

fn serve() -> Served {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let broker = Arc::new(Mutex::new(Broker::default()));
    let shared = Arc::clone(&broker);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let _ = answer(&shared, &mut stream.unwrap());
        }
    });
    Served { url, broker }
}

impl Served {
    fn code(&self, code: &str) -> &Self {
        self.broker.lock().unwrap().codes.push(code.to_owned());
        self
    }
    fn alive(&self) -> usize {
        self.broker.lock().unwrap().alive.len()
    }
}

struct Home(PathBuf);

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Home {
    fn new(name: &str) -> Self {
        let home =
            std::env::temp_dir().join(format!("duplex-connect-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        fs::create_dir_all(home.join("bin")).unwrap();
        Self(home)
    }

    /// A home with Claude Code, Codex and Gemini CLI, each with settings.
    fn lived_in(name: &str) -> Self {
        let home = Self::new(name);
        for (path, text) in [
            (".claude.json", CLAUDE),
            (".codex/config.toml", CODEX),
            (".gemini/settings.json", GEMINI),
        ] {
            home.put(path, text);
        }
        home.program("claude");
        home.program("gemini");
        home
    }

    fn put(&self, path: &str, text: &str) {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn program(&self, name: &str) {
        let name = if cfg!(windows) {
            format!("{name}.exe")
        } else {
            name.to_owned()
        };
        fs::write(self.0.join("bin").join(name), "").unwrap();
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.0.join(path)).unwrap()
    }

    fn computer(&self) -> Computer {
        Computer {
            env: HashMap::from([
                ("PATH".to_owned(), self.0.join("bin").display().to_string()),
                ("CONNECT_YES".to_owned(), "1".to_owned()),
            ]),
            home: self.0.clone(),
            adapter: self.0.join(".duplex-chat/adapter.json"),
            exe: env!("CARGO_BIN_EXE_duplex").into(),
        }
    }

    /// Every file but the copies kept beside the settings.
    fn files(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        fn walk(dir: &Path, found: &mut BTreeMap<PathBuf, Vec<u8>>) {
            for entry in fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, found);
                } else if !path.to_string_lossy().contains(".before-duplex-") {
                    found.insert(path.clone(), fs::read(&path).unwrap());
                }
            }
        }
        let mut found = BTreeMap::new();
        walk(&self.0, &mut found);
        found
    }

    fn connect(&self, served: &Served, code: &str) -> (Result<bool, String>, String) {
        let mut out = Vec::new();
        let done = connect(&self.computer(), &served.url, code, &mut out);
        (done, String::from_utf8(out).unwrap())
    }

    fn disconnect(&self) -> String {
        let mut out = Vec::new();
        assert_eq!(disconnect(&self.computer(), &mut out), Ok(true));
        String::from_utf8(out).unwrap()
    }
}

#[test]
fn a_computer_is_connected_again_and_disconnected_and_its_settings_end_as_they_began() {
    let (home, served) = (Home::lived_in("round"), serve());
    let before = home.files();
    let (done, said) = home.connect(served.code("one"), "one");
    assert_eq!(done, Ok(true), "{said}");
    assert!(!said.contains("dcc_secret"), "{said}");
    for name in ["Claude Code", "Codex", "Gemini CLI"] {
        assert!(said.contains(&format!("{name}: connected")), "{said}");
    }
    let exe = home.computer().program().display().to_string();
    let claude: Value =
        serde_json::from_str(&home.read(".claude.json").replace("\\ud83d", "")).unwrap();
    assert_eq!(
        claude["mcpServers"]["duplex"],
        json!({"type": "stdio", "command": exe, "args": ["mcp"]})
    );
    assert!(
        home.read(".codex/config.toml")
            .contains("[mcp_servers.duplex]\r\n")
    );
    assert!(
        home.read(".gemini/settings.json")
            .contains("// how I like it")
    );
    #[cfg(unix)]
    for private in ["adapter.json", "computer/record.json"] {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(home.0.join(".duplex-chat").join(private))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "{private}");
    }
    // The spent command again: nothing to do, then a repair, with the access it already has.
    let connected = home.files();
    let (done, said) = home.connect(&served, "one");
    assert!(
        done == Ok(true) && said.contains("already connected"),
        "{said}"
    );
    assert_eq!(home.files(), connected);
    home.put(".codex/config.toml", CODEX);
    fs::remove_file(home.computer().program()).unwrap();
    assert_eq!(home.connect(&served, "one").0, Ok(true));
    assert_eq!(home.files(), connected);
    assert_eq!(served.alive(), 1);
    home.disconnect();
    assert_eq!(home.files(), before);
    assert_eq!(served.alive(), 0);
    assert!(home.disconnect().contains("nothing to remove"));
}

#[test]
fn a_setup_made_by_hand_is_taken_over_and_comes_back() {
    let (home, served) = (Home::new("hand"), serve());
    home.put(".codex/config.toml", "[mcp_servers.duplex]\ncommand = '/opt/duplex' # mine\nargs = [\"mcp\"]\ntool_timeout_sec = 90\n");
    home.put(".claude.json", "{\"mcpServers\":{\"duplex\":{\"type\":\"stdio\",\"command\":\"/opt/duplex\",\"args\":[\"mcp\"],\"env\":{\"A\":\"b\"}}}}");
    home.put(".claude/settings.json", "{}");
    home.put(".duplex-chat/adapter.json", "{\"broker_url\": \"http://old:8790\", \"enrollment_token\": \"by-hand\", \"poll_seconds\": 5}");
    home.put(".duplex-chat/bindings/x", "kept");
    let before = home.files();
    let (done, said) = home.connect(served.code("one"), "one");
    assert_eq!(done, Ok(true), "{said}");
    assert!(said.contains("update the server entry in"), "{said}");
    let adapter: Value = serde_json::from_str(&home.read(".duplex-chat/adapter.json")).unwrap();
    assert_eq!(adapter["poll_seconds"], 5);
    assert_eq!(adapter["broker_url"], served.url.as_str());
    let codex = home.read(".codex/config.toml");
    assert!(
        codex.contains("tool_timeout_sec = 90") && !codex.contains("/opt/duplex"),
        "{codex}"
    );
    assert!(home.read(".claude.json").contains("\"A\""));
    let said = home.disconnect();
    assert!(said.contains("put back the earlier server entry"), "{said}");
    assert_eq!(home.files(), before);
    let seen = &served.broker.lock().unwrap().seen;
    assert!(!seen.iter().any(|t| t == "by-hand"), "not sent anywhere");
}

#[test]
fn a_file_that_does_not_parse_or_a_spent_code_changes_nothing() {
    let (home, served) = (Home::lived_in("refuse"), serve());
    let before = home.files();
    let (done, said) = home.connect(&served, "never-made");
    assert!(done.unwrap_err().contains("already used"), "{said}");
    assert_eq!(home.files(), before);
    served.code("one");
    for (path, text) in [
        (".claude.json", "{\"a\": 1,}"),
        (".codex/config.toml", "a = = 1"),
        (".duplex-chat/adapter.json", "{oops"),
    ] {
        let home = Home::lived_in("broken");
        home.put(path, text);
        let before = home.files();
        let (done, _) = home.connect(&served, "one");
        let why = done.unwrap_err();
        let name = path.rsplit('/').next().unwrap();
        assert!(why.contains(name) && why.contains("is not valid"), "{why}");
        assert_eq!(home.files(), before);
    }
    assert_eq!(served.broker.lock().unwrap().codes, ["one"], "still usable");
    let bare = Home::new("bare");
    let why = bare.connect(&served, "one").0.unwrap_err();
    assert!(why.starts_with("No agent program was found"), "{why}");
}

#[test]
fn a_failure_after_the_changes_undoes_them_and_ends_the_access() {
    let (home, served) = (Home::lived_in("undo"), serve());
    let before = home.files();
    served.code("one").broker.lock().unwrap().refuse = true;
    let (done, said) = home.connect(&served, "one");
    assert!(done.unwrap_err().contains("did not accept"), "{said}");
    assert!(said.contains("the changes were undone"), "{said}");
    assert_eq!(home.files(), before);
    assert_eq!(served.alive(), 0);
}

#[test]
fn moving_to_another_broker_ends_the_first_access_and_shows_it_to_no_other() {
    let (home, first, second) = (Home::lived_in("move"), serve(), serve());
    let before = home.files();
    assert_eq!(home.connect(first.code("one"), "one").0, Ok(true));
    assert_eq!(home.connect(second.code("two"), "two").0, Ok(true));
    assert_eq!((first.alive(), second.alive()), (0, 1));
    assert_eq!(second.broker.lock().unwrap().seen.len(), 1);
    home.disconnect();
    assert_eq!(home.files(), before);
}

#[test]
fn an_entry_changed_since_is_left_alone_when_disconnecting() {
    let (home, served) = (Home::lived_in("since"), serve());
    assert_eq!(home.connect(served.code("one"), "one").0, Ok(true));
    let mine = "{\"mcpServers\": {\"duplex\": {\"command\": \"/mine\"}}}";
    home.put(".claude.json", mine);
    let said = home.disconnect();
    assert!(said.contains(".claude.json alone"), "{said}");
    assert_eq!(home.read(".claude.json"), mine);
    assert_eq!(home.read(".codex/config.toml"), CODEX);
}

#[test]
fn without_a_terminal_it_shows_the_changes_and_makes_none() {
    let (home, served) = (Home::lived_in("ask"), serve());
    let before = home.files();
    let done = Command::new(env!("CARGO_BIN_EXE_duplex"))
        .args(["connect", &served.code("one").url, "one"])
        .env_clear()
        .env("HOME", &home.0)
        .env("USERPROFILE", &home.0)
        .env("PATH", home.0.join("bin"))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&done.stdout);
    assert_eq!(done.status.code(), Some(1), "{said}");
    assert!(
        said.contains("add the server to") && said.contains("CONNECT_YES=1"),
        "{said}"
    );
    assert_eq!(home.files(), before);
}

#[test]
fn a_file_changed_by_its_program_meanwhile_still_loses_what_was_added() {
    let (home, served) = (Home::lived_in("meanwhile"), serve());
    {
        let mut broker = served.code("one").broker.lock().unwrap();
        broker.refuse = true;
        broker.meanwhile = Some((home.0.join(".claude.json"), "{ \"new\": 1,".to_owned()));
    }
    let (done, said) = home.connect(&served, "one");
    assert!(
        done.is_err() && said.contains("the changes were undone"),
        "{said}"
    );
    assert_eq!(
        home.read(".claude.json"),
        CLAUDE.replacen('{', "{ \"new\": 1,", 1)
    );
    assert!(!home.0.join(".duplex-chat").exists());
}

#[test]
fn a_run_stopped_while_it_moves_to_another_address_loses_no_access() {
    let (home, first, second) = (Home::lived_in("stopped"), serve(), serve());
    let before = home.files();
    assert_eq!(home.connect(first.code("one"), "one").0, Ok(true));
    second.code("two").broker.lock().unwrap().hang = true;
    let mut run = Command::new(env!("CARGO_BIN_EXE_duplex"))
        .args(["connect", &second.url, "two"])
        .env_clear()
        .env("HOME", &home.0)
        .env("USERPROFILE", &home.0)
        .env("PATH", home.0.join("bin"))
        .env("CONNECT_YES", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_secs(1));
    run.kill().unwrap();
    run.wait().unwrap();
    assert_eq!(first.alive(), 1);
    home.disconnect();
    assert_eq!(first.alive(), 0);
    assert_eq!(home.files(), before);
}

#[test]
fn a_lost_record_leaves_no_entry_and_no_access_behind() {
    let (home, served) = (Home::lived_in("lost"), serve());
    assert_eq!(home.connect(served.code("one"), "one").0, Ok(true));
    let record = home.0.join(".duplex-chat/computer/record.json");
    fs::write(&record, "{").unwrap();
    assert!(
        home.connect(&served, "x")
            .0
            .unwrap_err()
            .contains("is damaged")
    );
    fs::remove_file(&record).unwrap();
    assert_eq!(home.connect(served.code("two"), "two").0, Ok(true));
    assert_eq!(served.alive(), 1, "the first access was ended");
    home.disconnect();
    assert_eq!(served.alive(), 0);
    assert_eq!(home.read(".codex/config.toml"), CODEX);
    assert!(!home.read(".claude.json").contains("duplex"));
    assert!(!home.0.join(".duplex-chat").exists());
}

#[test]
fn an_http_entry_and_an_odd_file_come_back_as_they_were() {
    let (home, served) = (Home::new("odd"), serve());
    home.put(".codex/config.toml", "[mcp_servers.duplex]\nurl = \"https://x\" # mine\n[mcp_servers.duplex.http_headers]\nA = \"b\"");
    home.put(
        ".gemini/settings.json",
        "{\"mcpServers\": {\"duplex\": {\"command\": \"x\", /* why */ \"trust\": true}}}",
    );
    home.put(".claude.json", "{ }");
    home.program("claude");
    home.program("gemini");
    let before = home.files();
    let (done, said) = home.connect(served.code("one"), "one");
    assert_eq!(done, Ok(true), "{said}");
    assert!(
        home.read(".gemini/settings.json")
            .contains("\"trust\":true")
    );
    home.disconnect();
    assert_eq!(home.files(), before);
}

#[test]
fn another_adapter_folder_is_not_emptied() {
    let (home, served) = (Home::lived_in("elsewhere"), serve());
    home.put("work/bindings/mine", "x");
    let mut computer = home.computer();
    computer.adapter = home.0.join("work/adapter.json");
    let before = home.files();
    let out = &mut Vec::new();
    assert_eq!(
        connect(&computer, &served.code("one").url, "one", out),
        Ok(true)
    );
    assert_eq!(disconnect(&computer, out), Ok(true));
    assert_eq!(home.files(), before);
}

#[cfg(unix)]
#[test]
fn a_link_to_a_file_that_is_not_there_yet_stays_a_link() {
    let (home, served) = (Home::new("link"), serve());
    fs::create_dir_all(home.0.join(".codex")).unwrap();
    fs::create_dir_all(home.0.join("dots")).unwrap();
    let link = home.0.join(".codex/config.toml");
    std::os::unix::fs::symlink("../dots/config.toml", &link).unwrap();
    assert_eq!(home.connect(served.code("one"), "one").0, Ok(true));
    assert!(link.is_symlink() && home.read("dots/config.toml").contains("duplex"));
    home.disconnect();
    assert!(link.is_symlink() && !home.0.join("dots/config.toml").exists());
}
