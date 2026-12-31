//! The gateway validates the function envelope only. It does not resolve JSON
//! Schema references or execute calls. Keep the returned policy tiny enough to
//! move into a long-lived response without retaining request data.
#[cfg(test)]
mod tests;

use super::{Budget, only, valid_name};
use anyhow::{Result, bail, ensure};
use serde_json::{Map, Value, json};

const MAX_DEFINITIONS: usize = 16;
const DEFINITION_LIMIT: usize = 64 * 1024;
pub(super) const ARGUMENT_LIMIT: usize = 64 * 1024;

pub(super) fn valid_arguments(arguments: &str) -> bool {
    arguments.len() <= ARGUMENT_LIMIT
        && crate::ai::json_within_budget(arguments.as_bytes(), 16_384)
        && serde_json::from_str::<Value>(arguments).is_ok_and(|v| v.is_object())
}

enum Choice {
    Auto,
    None,
    Required,
    Named(usize),
}

pub(in crate::ai) struct Tools {
    names: Vec<String>,
    choice: Choice,
}

impl Tools {
    pub(super) fn parse(fields: &Map<String, Value>) -> Result<Option<Box<Self>>> {
        let Some(definitions) = fields.get("tools") else {
            ensure!(
                !fields.contains_key("tool_choice") && !fields.contains_key("parallel_tool_calls"),
                "tool options require functions"
            );
            return Ok(None);
        };
        ensure!(
            fields.get("parallel_tool_calls").is_none_or(|v| v == false),
            "parallel functions unsupported"
        );
        let Some(definitions) = definitions.as_array() else {
            bail!("expected function list");
        };
        ensure!((1..=MAX_DEFINITIONS).contains(&definitions.len()));
        let mut names = Vec::with_capacity(definitions.len());
        for definition in definitions {
            let Some(name) = definition["name"].as_str().filter(|s| valid_name(s)) else {
                bail!("invalid function name");
            };
            ensure!(
                only(
                    definition,
                    &["type", "name", "description", "parameters", "strict"]
                ) && definition["type"] == "function"
                    && definition["parameters"].is_object()
                    && definition.get("description").is_none_or(Value::is_string)
                    && definition.get("strict").is_none_or(Value::is_boolean)
                    && !names.iter().any(|existing| existing == name)
                    && serde_json::to_writer(Budget(DEFINITION_LIMIT), definition).is_ok(),
                "invalid function definition"
            );
            names.push(name.to_owned());
        }
        let choice = match fields.get("tool_choice") {
            None => Choice::Auto,
            Some(v) if v == "auto" => Choice::Auto,
            Some(v) if v == "none" => Choice::None,
            Some(v) if v == "required" => Choice::Required,
            Some(v) if only(v, &["type", "name"]) && v["type"] == "function" => {
                let Some(index) = names.iter().position(|name| v["name"] == *name) else {
                    bail!("unknown function selection");
                };
                Choice::Named(index)
            }
            _ => bail!("invalid function selection"),
        };
        Ok(Some(Box::new(Self { names, choice })))
    }

    // Historical calls are independent of which function, if any, is
    // permitted in the *next* answer.
    pub(super) fn declared(&self, name: &str) -> bool {
        self.names.iter().any(|declared| declared == name)
    }

    pub(super) fn allows(&self, name: &str) -> bool {
        match self.choice {
            Choice::None => false,
            Choice::Named(i) => self.names[i] == name,
            _ => self.declared(name),
        }
    }

    pub(super) fn required(&self) -> bool {
        matches!(self.choice, Choice::Required | Choice::Named(_))
    }

    pub(super) fn populate(&self, result: &mut Value) {
        result["tools"] = self
            .names
            .iter()
            .map(|name| json!({"type":"function", "name":name}))
            .collect();
        result["tool_choice"] = match self.choice {
            Choice::Auto => "auto".into(),
            Choice::None => "none".into(),
            Choice::Required => "required".into(),
            Choice::Named(i) => json!({"type":"function", "name":self.names[i]}),
        };
    }
}
