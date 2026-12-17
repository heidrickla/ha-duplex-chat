//! The flow routes a session calls (docs/flows.md): propose a definition, start an approved
//! flow, and read the flows it may start and the runs it started or works in. A session cannot
//! approve a definition, decide a gate or run a check; the broker offers it no route for those.

use super::{Adapter, AdapterError};
use duplex_proto::client::quote;
use serde_json::{Value, json};

impl Adapter {
    /// Proposes a definition for the owner to approve; the same text again is the same proposal.
    pub fn propose_flow(&self, source: &str) -> Result<Value, AdapterError> {
        Ok(self.post(
            "/api/adapter/flows/definitions",
            Some(&json!({"source": source})),
        )?)
    }

    /// Starts the approved definition of `name` with its inputs.
    pub fn start_flow(&self, name: &str, inputs: &Value) -> Result<Value, AdapterError> {
        Ok(self.post(
            "/api/adapter/flows/start",
            Some(&json!({"name": name, "inputs": inputs})),
        )?)
    }

    /// The flows this session may start, its proposals awaiting the owner and the runs it started.
    pub fn flows(&self) -> Result<Value, AdapterError> {
        Ok(self.get("/api/adapter/flows")?)
    }

    pub fn flow_run(&self, run_id: &str) -> Result<Value, AdapterError> {
        Ok(self.get(&format!("/api/adapter/flows/runs/{}", quote(run_id, "")))?)
    }
}
