//! Optional, bounded scheduling diagnostics. These are header-time choices,
//! independent of whether a downstream stream later completes.
use crate::{model::AiTarget, web::RequestId};
use http::StatusCode;
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

const HISTORY: usize = 64;
const SKIPS: usize = 5;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    request_id: String,
    revision: u64,
    route: String,
    events: Vec<Event>,
    omitted: usize,
    #[serde(skip)]
    skips: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Event {
    id: String,
    reason: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cooldown_seconds: Option<u64>,
}

#[derive(Default)]
pub(super) struct History(Mutex<VecDeque<Arc<Record>>>);

impl History {
    pub(super) fn snapshot(&self) -> Value {
        let rows = self.0.lock().unwrap_or_else(|e| e.into_inner()).clone();
        Value::Array(
            rows.iter()
                .map(|entry| serde_json::json!(**entry))
                .collect(),
        )
    }
}

pub(in crate::ai) struct Trace<'a> {
    history: &'a History,
    record: Option<Box<Record>>,
}

impl super::Registry {
    pub(in crate::ai) fn trace(
        &self,
        request_id: Option<RequestId>,
        route: &str,
        revision: u64,
    ) -> Trace<'_> {
        Trace {
            history: &self.recent,
            record: request_id.map(|id| {
                Box::new(Record {
                    request_id: id.header().to_str().expect("ASCII UUID").into(),
                    revision,
                    route: route.into(),
                    events: Vec::new(),
                    omitted: 0,
                    skips: 0,
                })
            }),
        }
    }
}

impl Trace<'_> {
    pub(in crate::ai) fn note(
        &mut self,
        target: &AiTarget,
        reason: &'static str,
        status: Option<StatusCode>,
        cooldown_seconds: Option<u64>,
    ) {
        let Some(record) = self.record.as_mut() else {
            return;
        };
        // Busy/skipped deployments must not crowd actual attempts out of
        // the trace, even if every other target on this alias was rejected.
        if status.is_none() {
            if record.skips >= SKIPS {
                record.omitted += 1;
                return;
            }
            record.skips += 1;
        } else if record.events.len() - record.skips >= crate::ai::MAX_ATTEMPTS {
            record.omitted += 1;
            return;
        }
        record.events.push(Event {
            id: target.id.clone(),
            reason,
            status: status.map(|s| s.as_u16()),
            cooldown_seconds,
        });
    }
}

impl Drop for Trace<'_> {
    fn drop(&mut self) {
        if let Some(record) = self.record.take().filter(|r| !r.events.is_empty()) {
            let mut rows = self.history.0.lock().unwrap_or_else(|e| e.into_inner());
            if rows.len() == HISTORY {
                rows.pop_back();
            }
            rows.push_front(Arc::from(record));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_enabled_decisions_enter_history_and_attempts_have_reserved_space() {
        let registry = crate::ai::stats::Registry::default();
        let target = AiTarget {
            id: "deployment".into(),
            model: "private-upstream".into(),
            ..Default::default()
        };
        registry
            .trace(None, "ai", 0)
            .note(&target, "tpm", None, None);
        drop(registry.trace(Some(RequestId::generate()), "ai", 0));
        assert_eq!(registry.recent.snapshot(), serde_json::json!([]));
        for n in 0..=HISTORY {
            let mut trace = registry.trace(Some(RequestId::generate()), "ai", n as u64);
            for _ in 0..10 {
                trace.note(&target, "concurrency", None, None);
            }
            for _ in 0..3 {
                trace.note(
                    &target,
                    "provider_error",
                    Some(StatusCode::TOO_MANY_REQUESTS),
                    Some(5),
                );
            }
        }
        let history = registry.recent.snapshot();
        assert_eq!(history.as_array().unwrap().len(), HISTORY);
        assert_eq!(history[0]["revision"], HISTORY);
        assert_eq!(history[HISTORY - 1]["revision"], 1);
        assert_eq!(history[0]["omitted"], 5);
        assert_eq!(history[0]["events"].as_array().unwrap().len(), 8);
        assert_eq!(history[0]["events"][7]["status"], 429);
        assert_eq!(history[0]["events"][7]["cooldownSeconds"], 5);
        assert!(!history.to_string().contains("private-upstream"));
    }
}
