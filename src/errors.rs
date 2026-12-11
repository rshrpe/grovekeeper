//! How a failure is reported to a person or an agent: `{"error": kind, "reason": text}`.

use crate::policy::Denied;
use serde_json::{Value, json};

/// The error report of `error` and whether it is a consent refusal (`denied`).
pub fn report(error: &anyhow::Error) -> (Value, bool) {
    let denied = error.downcast_ref::<Denied>().is_some();
    let memory = error.downcast_ref::<crate::memory::RequestError>();
    let kind = match error.downcast_ref::<crate::graph::query::Failure>() {
        Some(failure) => failure.kind,
        None if denied => "denied",
        None if memory.is_some() => "invalid_memory_request",
        None => "error",
    };
    let mut report = json!({ "error": kind, "reason": format!("{error:#}") });
    if let Some(memory) = memory.filter(|m| !m.duplicates.is_empty()) {
        report["duplicates"] = memory.duplicates.clone().into();
    }
    (report, denied)
}
