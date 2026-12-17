//! The runtime contract: the named clauses the adapter rests on in Claude Code, Codex and Grok,
//! each with a check. A new runtime release is used as it is; only a clause that fails on it
//! is a breach, reported to the broker, which logs it and flags it for a fix.

pub mod contract;
pub mod probe;

pub use contract::{Clause, Evidence, Exit, Observation, Verdict, WakeOutcome, classify};

use crate::compat::{newer, version_key};
use crate::identity::{Host, Runtime, missing_inbox_vars};
use crate::log;
use duplex_proto::BrokerClient;
use duplex_proto::client::Method;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap};

/// `bridge_status.runtime_contract`: per runtime, its version, the version the adapter was
/// reviewed against, each clause's last verdict, and a warning only for a breached clause.
/// A newer runtime whose clauses hold is "unreviewed, contract passing", never a warning.
pub fn summary(
    runtime: &HashMap<String, String>,
    built_against: &Value,
    verdicts: &BTreeMap<Clause, Verdict>,
) -> Value {
    let mut names: Vec<&String> = runtime.keys().collect();
    names.sort();
    let mut out = Map::new();
    for name in names {
        let version = runtime[name].as_str();
        let built = built_against[name.as_str()]["version"]
            .as_str()
            .unwrap_or("");
        let mut clauses = Map::new();
        let mut breached = Vec::new();
        for clause in Clause::of(name) {
            let kind = verdicts.get(&clause).map_or("unchecked", Verdict::kind);
            if let Some(Verdict::Breach(evidence)) = verdicts.get(&clause) {
                breached.push(format!("{}: {evidence}", clause.name()));
            }
            clauses.insert(clause.name().to_owned(), json!(kind));
        }
        let standing = if !breached.is_empty() {
            "contract breached"
        } else if version_key(version).is_none() {
            "version unknown"
        } else if newer(version, built) {
            "unreviewed, contract passing"
        } else {
            "reviewed"
        };
        let mut entry = json!({
            "version": version,
            "built_against": built,
            "standing": standing,
            "clauses": clauses,
        });
        if !breached.is_empty() {
            entry["warning"] = json!(format!(
                "{name} {version} breaks what the adapter rests on ({}); the broker has it logged and flagged",
                breached.join("; ")
            ));
        }
        out.insert(name.clone(), entry);
    }
    Value::Object(out)
}

/// Whether a live breach the broker lists still stands against an adapter of version `mine`: an
/// open one does; a fixed one (`fixed_in`) only while the adapter is older than the fix, since the
/// broker holds that adapter below the floor and releases one at or past it. A broker before the
/// states shows an open breach with `fixed_in` set the same way. A version that does not read
/// counts as standing.
fn stands(breach: &Value, mine: &str) -> bool {
    match breach["fixed_in"].as_str() {
        Some(fix) if version_key(fix).is_some() && version_key(mine).is_some() => newer(fix, mine),
        _ => true,
    }
}

/// Adds to a `summary` the broker's live breaches on this session's runtime version (from
/// `GET /api/adapter/binding`), each as the broker shows it (`check`, `state`, `transitions`,
/// `reporters`, `fixed_in`); None is a broker that does not report them. `adapter` is this
/// adapter's version. `open_breaches` holds those that stand against it and warn; a breach
/// fixed in an adapter at or before this one is under `fixed_breaches` and warns nothing. A
/// breach the adapter has not seen itself still warns.
pub fn with_open_breaches(contract: &mut Value, open: Option<&[Value]>, adapter: &str) {
    let Some(entries) = contract.as_object_mut() else {
        return;
    };
    for entry in entries.values_mut() {
        let Some(found) = open else {
            entry["open_breaches"] = json!("unknown: the broker does not report them");
            continue;
        };
        let (standing, fixed): (Vec<&Value>, Vec<&Value>) = found
            .iter()
            .filter(|b| b["state"] != "closed")
            .partition(|b| stands(b, adapter));
        entry["open_breaches"] = json!(standing);
        entry["fixed_breaches"] = json!(fixed);
        let named: Vec<String> = standing
            .iter()
            .filter_map(|b| {
                let clause = b["clause"].as_str()?;
                Some(match b["fixed_in"].as_str() {
                    Some(fix) => format!("{clause}, fixed in adapter {fix}"),
                    None => clause.to_owned(),
                })
            })
            .collect();
        if !named.is_empty() && entry.get("warning").is_none() {
            entry["standing"] = json!("contract breached");
            entry["warning"] = json!(format!(
                "the broker has breaches on this version ({}); they are logged and flagged",
                named.join("; ")
            ));
        }
    }
}

/// What the broker answers of a hold on this session's claims; absent from a broker before holds
/// were computed.
pub const HOLD_UNKNOWN: &str = "unknown: the broker does not report it";

/// `bridge_status.runtime_hold` from the binding's `runtime_hold`: null when nothing holds the
/// session, else what does, with the reason in words. A floor hold (`floor_id`, `clause`,
/// `min_adapter`) lasts until this adapter is updated or the owner drops the floor; a breach
/// hold (`breach_id`, `clause`) until the breach is fixed or closed.
pub fn held_by(hold: Option<&Value>) -> Value {
    let Some(hold) = hold else {
        return json!(HOLD_UNKNOWN);
    };
    let Some(found) = hold.as_object() else {
        return Value::Null;
    };
    let mut out = found.clone();
    let clause = hold["clause"].as_str().unwrap_or("a clause");
    let reason = match hold["kind"].as_str() {
        Some("floor") => format!(
            "this adapter is older than {}, which fixed {clause} on this runtime version; update it, or the owner drops the floor",
            hold["min_adapter"].as_str().unwrap_or("the fixing version")
        ),
        _ => format!(
            "the broker holds this session for the breach of {clause}; its messages wait queued until it is fixed or closed"
        ),
    };
    out.insert("reason".to_owned(), json!(reason));
    Value::Object(out)
}

/// The start-time breach of a host that cannot bind: a Claude host whose environment lacks
/// the session's inbox, or a Grok host that names no session. None for a host that can bind or
/// that is not identified.
pub fn unbound_breach(host: Host, env: &HashMap<String, String>) -> Option<(Clause, Evidence)> {
    if host == Host::Pull(Runtime::Grok) {
        return match probe::grok_session_env(env.get("GROK_SESSION_ID").map(String::as_str)) {
            Verdict::Breach(evidence) => Some((Clause::GrokMcpSessionEnv, evidence)),
            _ => None,
        };
    }
    if host != Host::Claude {
        return None;
    }
    let missing = missing_inbox_vars(env);
    (!missing.is_empty()).then(|| {
        let evidence = Evidence::new(
            "Claude Code gave the server no usable inbox",
            None,
            &format!("missing: {}", missing.join(", ")),
        );
        (Clause::ClaudeInboxAccepts, evidence)
    })
}

/// Tells the broker, with the enrollment token, of the breach that keeps this host from
/// binding (`POST /api/adapter/unbound`); called once per process. An unidentified host or one
/// that can bind sends nothing. Returns whether the broker took a report.
pub fn tell_unbound(
    client: &BrokerClient,
    enrollment_token: &str,
    host: Host,
    env: &HashMap<String, String>,
    runtime_version: &dyn Fn() -> String,
) -> bool {
    let Some((clause, evidence)) = unbound_breach(host, env) else {
        return false;
    };
    let body = json!({
        "provider": host.name(),
        "runtime_version": runtime_version(),
        "adapter_version": env!("CARGO_PKG_VERSION"),
        "clause": clause.name(),
        "verdict": "breach",
        "evidence": evidence.to_json(),
    });
    match client.call(
        Method::Post,
        "/api/adapter/unbound",
        Some(&body),
        enrollment_token,
    ) {
        Ok(_) => true,
        Err(err) if matches!(err.status(), Some(404 | 405)) => {
            log::info("the broker takes no unbound report");
            false
        }
        Err(err) => {
            log::info(format!("unbound breach not reported: {err}"));
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compat::manifest;

    fn runtime(claude: &str) -> HashMap<String, String> {
        HashMap::from([("claude_code".to_owned(), claude.to_owned())])
    }

    fn passing() -> BTreeMap<Clause, Verdict> {
        Clause::of("claude_code")
            .map(|c| (c, Verdict::Pass))
            .collect()
    }

    #[test]
    fn a_grok_host_that_names_no_session_is_unbound_and_one_that_names_it_is_not() {
        let grok = Host::Pull(Runtime::Grok);
        let (clause, _) = unbound_breach(grok, &HashMap::new()).expect("unbound");
        assert_eq!(clause, Clause::GrokMcpSessionEnv);
        let slash = HashMap::from([("GROK_SESSION_ID".to_owned(), "a/b".to_owned())]);
        assert!(unbound_breach(grok, &slash).is_some());
        let named = HashMap::from([(
            "GROK_SESSION_ID".to_owned(),
            "3d282896-7751-42a7-905c-d391c95af9d3".to_owned(),
        )]);
        assert!(unbound_breach(grok, &named).is_none());
        assert!(unbound_breach(Host::Pull(Runtime::Cursor), &HashMap::new()).is_none());
    }

    #[test]
    fn a_newer_runtime_whose_clauses_pass_warns_nothing() {
        let built = manifest()["built_against"].clone();
        let newer_one = summary(&runtime("2.2.0"), &built, &passing());
        let entry = &newer_one["claude_code"];
        assert_eq!(entry["standing"], "unreviewed, contract passing");
        assert_eq!(entry["built_against"], "2.1.332");
        assert!(entry.get("warning").is_none(), "{entry}");
        assert_eq!(entry["clauses"]["claude.record.status"], "pass");
        let same = summary(&runtime("2.1.332"), &built, &passing());
        assert_eq!(same["claude_code"]["standing"], "reviewed");
        let unchecked = summary(&runtime("2.2.0"), &built, &BTreeMap::new());
        assert!(unchecked["claude_code"].get("warning").is_none());
        assert_eq!(
            unchecked["claude_code"]["clauses"]["claude.inbox.accepts"],
            "unchecked"
        );

        let mut breached = passing();
        breached.insert(
            Clause::ClaudeRecordStatus,
            Verdict::Breach(Evidence::new("a status", None, "\"napping\"")),
        );
        let warned = summary(&runtime("2.1.332"), &built, &breached);
        assert_eq!(warned["claude_code"]["standing"], "contract breached");
        assert!(
            warned["claude_code"]["warning"]
                .as_str()
                .unwrap()
                .contains("claude.record.status: a status: \"napping\"")
        );
    }
}
