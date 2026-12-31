//! Reconcile one streamed call with its snapshots without buffering deltas.
use super::super::{project::Function, tools};
use anyhow::{Result, bail, ensure};
use serde_json::Value;
use sha2::{Digest, Sha256};

#[derive(Default)]
pub(super) struct Calls {
    // Once a text/reasoning item has used an index, do not let a later
    // function claim that index. No per-message map survives long streams.
    first_free: u64,
    call: Option<Box<Call>>,
}

#[derive(PartialEq)]
enum Phase {
    Streaming,
    ArgumentsDone,
    ItemDone,
}

struct Call {
    index: u64,
    id: String,
    call_id: String,
    name: String,
    phase: Phase,
    bytes: usize,
    digest: Sha256,
}

impl Call {
    fn matches(&self, arguments: &str) -> bool {
        arguments.len() == self.bytes
            && Sha256::digest(arguments.as_bytes()) == self.digest.clone().finalize()
    }

    fn check(&self, item: &Function<'_>) -> Result<()> {
        ensure!(
            self.index == item.index
                && self.id == item.id
                && self.call_id == item.call_id
                && self.name == item.name
                && self.matches(item.arguments),
            "inconsistent function snapshot"
        );
        Ok(())
    }
}

impl Calls {
    pub(super) fn other(&mut self, index: u64, id: &Value) -> Result<()> {
        if let Some(call) = &self.call {
            ensure!(index != call.index && id != call.id.as_str());
        }
        self.first_free = self.first_free.max(index + 1);
        Ok(())
    }

    pub(super) fn item(&mut self, item: &Function<'_>, status: &str) -> Result<()> {
        match (&mut self.call, status) {
            (None, "in_progress") => {
                ensure!(item.index >= self.first_free);
                self.call = Some(Box::new(Call {
                    index: item.index,
                    id: item.id.to_owned(),
                    call_id: item.call_id.to_owned(),
                    name: item.name.to_owned(),
                    phase: Phase::Streaming,
                    bytes: 0,
                    digest: Sha256::new(),
                }));
            }
            (Some(call), "completed") if call.phase == Phase::ArgumentsDone => {
                call.check(item)?;
                call.phase = Phase::ItemDone;
            }
            _ => bail!("unexpected function item"),
        }
        Ok(())
    }

    pub(super) fn arguments(
        &mut self,
        index: u64,
        value: &mut Value,
        out: &mut Value,
        done: bool,
    ) -> Result<()> {
        let Some(call) = &mut self.call else {
            bail!("missing function item")
        };
        ensure!(
            call.phase == Phase::Streaming
                && call.index == index
                && value["item_id"] == call.id.as_str()
                && value
                    .get("call_id")
                    .is_none_or(|v| v == call.call_id.as_str())
                && value.get("name").is_none_or(|v| v == call.name.as_str()),
            "unexpected argument event"
        );
        let field = if done { "arguments" } else { "delta" };
        let Some(text) = value[field].as_str() else {
            bail!("missing function arguments")
        };
        if done {
            ensure!(call.matches(text) && tools::valid_arguments(text));
            call.phase = Phase::ArgumentsDone;
            out["name"] = call.name.as_str().into();
        } else {
            ensure!(text.len() <= tools::ARGUMENT_LIMIT - call.bytes);
            call.bytes += text.len();
            call.digest.update(text.as_bytes());
        }
        out[field] = value[field].take();
        Ok(())
    }

    pub(super) fn snapshot(
        &mut self,
        response: &Value,
        status: &str,
        item: Option<Function<'_>>,
    ) -> Result<()> {
        match (&self.call, item) {
            (None, None) => {
                if status == "in_progress"
                    && let Some(items) = response["output"].as_array()
                {
                    self.first_free = self.first_free.max(items.len() as u64);
                }
                Ok(())
            }
            (Some(call), Some(item)) => {
                ensure!(status == "incomplete" || call.phase == Phase::ItemDone);
                call.check(&item)?;
                if call.phase == Phase::Streaming {
                    item.validate_arguments()?;
                }
                Ok(())
            }
            _ => bail!("inconsistent function sequence"),
        }
    }
}
