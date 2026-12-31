//! Keep the optional declaration separate from protocol conversion. It can
//! narrow a deployment's remit, never expand an adapter's supported surface.
use super::Task;
use crate::model::AiTarget;
use anyhow::{Result, ensure};
use serde_json::Value;

const FEATURES: [&str; 6] = [
    "tools",
    "vision",
    "jsonObject",
    "jsonSchema",
    "stream",
    "streamUsage",
];

pub(super) fn validate(target: &AiTarget) -> Result<()> {
    let Some(features) = target.capabilities.as_deref() else {
        return Ok(());
    };
    let id = &target.id;
    ensure!(features.len() <= FEATURES.len(), "AI 目标 {id} 能力项过多");
    for (i, feature) in features.iter().enumerate() {
        let name = feature.as_str();
        ensure!(
            FEATURES.contains(&name) && !features[..i].contains(feature),
            "AI 目标 {id} 能力项未知或重复"
        );
        ensure!(
            match target.task.as_str() {
                "embeddings" => false,
                "responses" => matches!(name, "stream" | "tools" | "jsonObject" | "jsonSchema"),
                _ => target.provider != "anthropic" || name != "jsonObject",
            },
            "AI 目标 {id} 当前任务和协议不支持 {name}"
        );
        ensure!(
            name != "streamUsage" || features.iter().any(|f| f == "stream"),
            "AI 目标 {id} 声明 streamUsage 时必须同时声明 stream"
        );
    }
    Ok(())
}

/// At most one linear pass over the message list, even with hundreds of
/// candidate deployments. No copying of messages or tool payloads.
#[derive(Default)]
pub(super) struct Required {
    tools: bool,
    vision: bool,
    json_object: bool,
    json_schema: bool,
    stream: bool,
    stream_usage: bool,
}

impl Required {
    pub(super) fn from_input(task: Task, stream: bool, input: &Value) -> Self {
        let mut required = Self {
            stream,
            ..Default::default()
        };
        if task == Task::Responses {
            // Input::parse requires explicit declarations for every tool
            // field and every historical pair, even for tool_choice=none.
            required.tools = input.get("tools").is_some();
            let format = &input["text"]["format"]["type"];
            required.json_object = format == "json_object";
            required.json_schema = format == "json_schema";
            return required;
        }
        if task != Task::Chat {
            return required;
        }
        required.tools = [
            "tools",
            "functions",
            "tool_choice",
            "function_call",
            "parallel_tool_calls",
        ]
        .into_iter()
        .any(|key| !input[key].is_null());
        for message in input["messages"].as_array().into_iter().flatten() {
            required.tools |= matches!(message["role"].as_str(), Some("tool" | "function"))
                || !message["tool_calls"].is_null()
                || !message["function_call"].is_null()
                || !message["tool_call_id"].is_null();
            if !required.vision {
                required.vision = message["content"].as_array().is_some_and(|parts| {
                    parts.iter().any(|p| {
                        matches!(
                            p["type"].as_str(),
                            Some("image_url" | "input_image" | "image")
                        ) || !p["image_url"].is_null()
                    })
                });
            }
            if required.vision && required.tools {
                break;
            }
        }
        let format = &input["response_format"]["type"];
        required.json_object = format == "json_object";
        required.json_schema = format == "json_schema";
        required.stream_usage = input["stream_options"]["include_usage"] == true;
        required
    }

    pub(super) fn compatible(&self, target: &AiTarget) -> bool {
        let Some(features) = target.capabilities.as_deref() else {
            // Existing Responses deployments opt into tools and structured
            // output explicitly. Legacy text and streamed text remain enabled.
            return target.task != "responses"
                || !(self.tools || self.json_object || self.json_schema);
        };
        let has = |name: &str| features.iter().any(|f| f == name);
        (!self.stream || has("stream"))
            && (!self.stream_usage || has("streamUsage"))
            && (!self.vision || has("vision"))
            && (!self.tools || has("tools"))
            && (!self.json_schema || has("jsonSchema"))
            && (!self.json_object || has("jsonObject"))
    }
}
