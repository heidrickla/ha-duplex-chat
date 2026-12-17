//! `duplex files`: an integration filesystem. Issues and pull requests on a Gitea or Forgejo forge
//! and on GitHub become Markdown files with YAML front matter under one root, kept current by
//! polling with conditional requests, so an agent reads them with `ls`, `cat` and `grep`. Where the
//! config turns write-back on, an agent opens an issue, comments, or changes state and labels by
//! writing files. Subscribed Duplex sessions get a notice when an item changes. See `docs/files.md`.

pub mod config;
pub mod forge;
pub mod http;
pub mod markdown;
pub mod model;
pub mod notify;
pub mod store;
pub mod sync;

use std::path::PathBuf;

pub const USAGE: &str = "\
duplex files: issues and pull requests as a Markdown file tree

Usage:
  duplex files sync --config FILE [--once]   keep the tree current; --once runs one pass and exits
  duplex files check --config FILE           read the config and say what it mirrors

The config is JSON; docs/files.md describes it. Exit status: 0 done, 1 a pass had errors,
2 the arguments or the config are wrong.";

/// The commands' outcome as an exit status.
pub fn main(args: &[String]) -> u8 {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let (command, config, once) = match words.as_slice() {
        ["sync", "--config", path] => ("sync", *path, false),
        ["sync", "--config", path, "--once"] | ["sync", "--once", "--config", path] => {
            ("sync", *path, true)
        }
        ["check", "--config", path] => ("check", *path, false),
        _ => {
            eprintln!("{USAGE}");
            return 2;
        }
    };
    let config = match config::Config::load(&PathBuf::from(config)) {
        Ok(config) => config,
        Err(why) => {
            eprintln!("{why}");
            return 2;
        }
    };
    if command == "check" {
        println!("root {}", config.root.display());
        for provider in &config.providers {
            for repo in &provider.repos {
                println!(
                    "{}/{} from {} ({}){}",
                    provider.name,
                    repo.repo,
                    provider.api_root(),
                    if provider.writes(repo) {
                        "write-back on"
                    } else {
                        "read only"
                    },
                    if repo.notify.is_empty() {
                        String::new()
                    } else {
                        format!(", notices to {}", repo.notify.join(", "))
                    }
                );
            }
        }
        return 0;
    }
    let log = Box::new(|line: &str| eprintln!("{} {line}", store::rfc3339(store::now())));
    let mut engine = match sync::Engine::new(config, log, store::now) {
        Ok(engine) => engine,
        Err(why) => {
            eprintln!("{why}");
            return 2;
        }
    };
    loop {
        let report = engine.pass();
        let requests: Vec<String> = engine
            .requests()
            .iter()
            .map(|(name, n)| format!("{name} {n}"))
            .collect();
        eprintln!(
            "{} pass: {} written, {} unchanged, {} sent, {} notices, {} errors; requests so far: {}",
            store::rfc3339(store::now()),
            report.written,
            report.unchanged,
            report.sent,
            report.notices,
            report.errors.len(),
            requests.join(", ")
        );
        for (provider, until) in &report.rate_limited {
            eprintln!("{provider}: rate limited until {}", store::rfc3339(*until));
        }
        if once {
            return u8::from(!report.errors.is_empty());
        }
        std::thread::sleep(engine.interval());
    }
}
