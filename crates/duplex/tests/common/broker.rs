//! The real broker app from this tree (`duplex_broker/src`), served by uvicorn on a port of its
//! own, for the integration tests that need it: `broker_it` and `opencode_fake`. Needs a Python
//! with the broker's runtime dependencies, named by `DUPLEX_BROKER_PYTHON`.

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub const ENROLL: &str = "it-enroll-token-91c2";
pub const PAIRING: &str = "it-pairing-5d0a";

const SERVE: &str = r#"
import os, socket, sys, uvicorn
from duplex_broker.api import Settings, create_app
from duplex_broker.store import Store
store = Store(sys.argv[1], owner="owner")
settings = Settings(enrollment_token=os.environ["IT_ENROLL"], pairing_code=os.environ["IT_PAIRING"],
                    owner_name="Sam", collaboration_sweep=0.2, services={"forge-queue": "it-service-fq"})
# The broker binds its own port and names it, so no other test's broker can be on it.
sock = socket.socket()
sock.bind(("127.0.0.1", 0))
named = sys.argv[2] + ".tmp"
with open(named, "w") as f:
    f.write(str(sock.getsockname()[1]))
os.replace(named, sys.argv[2])
config = uvicorn.Config(create_app(store, settings), log_level="warning")
uvicorn.Server(config).run(sockets=[sock])
"#;

pub struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("duplex-it-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub struct Served {
    pub child: Child,
    pub url: String,
}

impl Drop for Served {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub fn serve(dir: &Path) -> Served {
    let python = std::env::var("DUPLEX_BROKER_PYTHON")
        .expect("DUPLEX_BROKER_PYTHON names a Python with the broker's dependencies");
    let src = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("duplex_broker")
        .join("src");
    assert!(src.join("duplex_broker").is_dir(), "{}", src.display());
    let script = dir.join("serve.py");
    std::fs::write(&script, SERVE).unwrap();
    let port_file = dir.join("broker.port");
    let child = Command::new(python)
        .arg(&script)
        .arg(dir.join("broker.db"))
        .arg(&port_file)
        .env("PYTHONPATH", &src)
        .env("IT_ENROLL", ENROLL)
        .env("IT_PAIRING", PAIRING)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // A port picked here and handed over could be taken by another test's broker meanwhile, and this
    // test would then talk to that one; the broker binds its own and names it in `broker.port`.
    let mut served = Served {
        child,
        url: String::new(),
    };
    let deadline = Instant::now() + Duration::from_secs(30);
    let port = loop {
        if let Ok(port) = std::fs::read_to_string(&port_file) {
            break port;
        }
        assert!(
            Instant::now() < deadline,
            "the broker did not name its port"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    served.url = format!("http://127.0.0.1:{port}");
    while ureq::get(&format!("{}/health", served.url)).call().is_err() {
        assert!(
            Instant::now() < deadline,
            "the broker did not answer /health"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    served
}

pub fn call(method: &str, url: &str, bearer: &str, body: Option<Value>) -> Value {
    let auth = format!("Bearer {bearer}");
    let answer = match (method, body) {
        ("GET", _) => ureq::get(url).header("authorization", &auth).call(),
        (_, Some(body)) => ureq::post(url)
            .header("authorization", &auth)
            .send_json(&body),
        (_, None) => ureq::post(url).header("authorization", &auth).send_empty(),
    };
    let mut answer = answer.unwrap_or_else(|e| panic!("{method} {url}: {e}"));
    let text = answer.body_mut().read_to_string().unwrap();
    if text.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&text).unwrap()
    }
}
