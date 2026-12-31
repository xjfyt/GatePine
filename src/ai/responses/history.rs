//! Accept only local, adjacent function/result pairs. IDs provide correlation,
//! never identity or authorization. Re-key each pair for every provider attempt.
use super::{Tools, message, only, text, tools::valid_arguments};
use anyhow::{Result, bail, ensure};
use serde::{Serialize, Serializer, ser::SerializeSeq};
use serde_json::Value;

const PAIR_LIMIT: usize = 16;
const RESULT_LIMIT: usize = 128 * 1024;

fn local_pair(call: &Value) -> bool {
    let Some(suffix) = call["call_id"]
        .as_str()
        .and_then(|s| s.strip_prefix("call_"))
    else {
        return false;
    };
    let Some((nonce, index)) = suffix.split_once('_') else {
        return false;
    };
    nonce.len() == 32
        && nonce
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && (1..=10).contains(&index.len())
        && (index.len() == 1 || !index.starts_with('0'))
        && index.bytes().all(|b| b.is_ascii_digit())
        && index.parse::<u32>().is_ok()
        && call
            .get("id")
            .is_none_or(|id| id.as_str().and_then(|s| s.strip_prefix("fc_")) == Some(suffix))
}

pub(super) struct History<'a> {
    items: &'a [Value],
    pairs: Vec<usize>,
}

impl<'a> History<'a> {
    pub(super) fn parse(input: &'a Value, tools: Option<&Tools>) -> Result<Option<Self>> {
        if text(input) {
            return Ok(None);
        }
        let Some(items) = input.as_array().filter(|v| !v.is_empty()) else {
            bail!("expected response input");
        };
        // Store only up to sixteen offsets. Plain text or message arrays need
        // neither allocation nor a second validation pass on a retry.
        let mut pairs: Vec<usize> = Vec::new();
        let mut i = 0;
        while i < items.len() {
            let call = &items[i];
            if message(call) {
                i += 1;
                continue;
            }
            let (Some(tools), Some(result)) = (tools, items.get(i + 1)) else {
                bail!("expected declared function and result");
            };
            ensure!(
                pairs.len() < PAIR_LIMIT
                    && only(
                        call,
                        &["type", "name", "call_id", "arguments", "id", "status"]
                    )
                    && call["type"] == "function_call"
                    && call["name"].as_str().is_some_and(|n| tools.declared(n))
                    && call.get("status").is_none_or(|v| v == "completed")
                    && local_pair(call)
                    && pairs
                        .iter()
                        .all(|&p| items[p]["call_id"] != call["call_id"])
                    && call["arguments"].as_str().is_some_and(valid_arguments),
                "invalid function call"
            );
            ensure!(
                only(result, &["type", "call_id", "output"])
                    && result["type"] == "function_call_output"
                    && result["call_id"] == call["call_id"]
                    && result["output"]
                        .as_str()
                        .is_some_and(|s| s.len() <= RESULT_LIMIT),
                "invalid function result"
            );
            pairs.push(i);
            i += 2;
        }
        Ok((!pairs.is_empty()).then_some(Self { items, pairs }))
    }
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Entry<'a> {
    FunctionCall {
        call_id: &'a str,
        name: &'a Value,
        arguments: &'a Value,
    },
    FunctionCallOutput {
        call_id: &'a str,
        output: &'a Value,
    },
}

impl Serialize for History<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(self.items.len()))?;
        let nonce = uuid::Uuid::new_v4().simple();
        let mut start = 0;
        for &i in &self.pairs {
            for message in &self.items[start..i] {
                seq.serialize_element(message)?;
            }
            let call_id = format!("call_{nonce}_{i}");
            seq.serialize_element(&Entry::FunctionCall {
                call_id: &call_id,
                name: &self.items[i]["name"],
                arguments: &self.items[i]["arguments"],
            })?;
            seq.serialize_element(&Entry::FunctionCallOutput {
                call_id: &call_id,
                output: &self.items[i + 1]["output"],
            })?;
            start = i + 2;
        }
        for message in &self.items[start..] {
            seq.serialize_element(message)?;
        }
        seq.end()
    }
}
