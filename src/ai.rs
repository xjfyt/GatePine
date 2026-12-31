//! Opt-in OpenAI-compatible ingress. One immutable snapshot supplies the route,
//! deployment, service and client ACL throughout a request and its fallbacks.
mod adapters;
mod capabilities;
mod request;
mod responses;
pub mod stats;
#[cfg(test)]
mod tests;
mod validation;

pub(crate) use validation::name as valid_alias;
pub use validation::validate;

use crate::{
    model::{AiTarget, Route},
    proxy,
    runtime::{Runtime, Snapshot},
};
use axum::{
    Json,
    extract::Request,
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use rand::Rng;
use serde_json::{Value, json};
use std::{collections::BTreeSet, net::SocketAddr};

type Outcome = (Response, String, String, Option<stats::Lease>);

const MAX_ATTEMPTS: usize = 3;
const CAPACITY_ENV: &str = "GATEPINE_AI_MAX_INFLIGHT";
const CAPACITY_ERROR: &str = "GATEPINE_AI_MAX_INFLIGHT 须为 1 到 1024 的正整数";

fn parse_capacity(value: &str) -> anyhow::Result<usize> {
    value
        .parse::<usize>()
        .ok()
        .filter(|n| (1..=1024).contains(n) && value.bytes().all(|b| b.is_ascii_digit()))
        .ok_or_else(|| anyhow::anyhow!(CAPACITY_ERROR))
}

pub fn capacity() -> anyhow::Result<usize> {
    match std::env::var(CAPACITY_ENV) {
        Ok(value) => parse_capacity(&value),
        Err(std::env::VarError::NotPresent) => Ok(32),
        Err(std::env::VarError::NotUnicode(_)) => anyhow::bail!(CAPACITY_ERROR),
    }
}

// The raw byte bound alone cannot contain serde_json::Value amplification
// for large arrays of very small elements. Count structural separators
// outside strings before building either an input or output object tree.
fn json_within_budget(bytes: &[u8], limit: usize) -> bool {
    let mut quoted = false;
    let mut escape = false;
    let mut cost = 0;
    for &b in bytes {
        if escape {
            escape = false;
        } else if quoted && b == b'\\' {
            escape = true;
        } else if b == b'"' {
            quoted = !quoted;
        } else if !quoted && matches!(b, b',' | b'{' | b'[') {
            cost += 1;
            if cost > limit {
                return false;
            }
        }
    }
    true
}

fn error(status: StatusCode, code: &'static str) -> Response {
    let kind = match status {
        StatusCode::TOO_MANY_REQUESTS => "rate_limit_error",
        status if status.is_client_error() => "invalid_request_error",
        _ => "api_error",
    };
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"error":{
            "type":kind, "code":code, "message":status.canonical_reason().unwrap_or("Gateway error")
        }})),
    )
        .into_response()
}

fn local(response: Response) -> Outcome {
    (response, String::new(), String::new(), None)
}

fn reject(status: StatusCode, code: &'static str) -> Outcome {
    local(error(status, code))
}

fn permitted(models: &[String], alias: &str) -> bool {
    models.is_empty() || models.iter().any(|name| name == alias)
}

fn models(snap: &Snapshot, route: &Route, peer: SocketAddr, allowed: &[String]) -> Outcome {
    let names: BTreeSet<&str> = snap
        .config
        .ai_targets
        .iter()
        .filter(|t| {
            t.route_id == route.id
                && permitted(allowed, &t.alias)
                && snap.index.allows(&t.service_id, peer.ip())
        })
        .map(|t| t.alias.as_str())
        .collect();
    let data: Vec<_> = names
        .into_iter()
        .map(|id| {
            json!({
                "id":id, "object":"model", "created":0, "owned_by":"gatepine"
            })
        })
        .collect();
    local(
        (
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({"object":"list","data":data})),
        )
            .into_response(),
    )
}

// Draw without replacement. Only the best remaining priority participates in
// each weighted draw, so a standby cannot unexpectedly take primary traffic.
fn take<'a>(
    choices: &mut Vec<&'a AiTarget>,
    draw: impl FnOnce(u32) -> u32,
) -> Option<&'a AiTarget> {
    if choices.len() <= 1 {
        return choices.pop();
    }
    let priority = choices.iter().map(|t| t.priority).min()?;
    let weight = |t: &AiTarget| u32::from(t.weight.max(1));
    let total = choices
        .iter()
        .filter(|t| t.priority == priority)
        .map(|t| weight(t))
        .sum();
    let mut ticket = draw(total);
    let i = choices.iter().position(|t| {
        if t.priority != priority {
            return false;
        }
        if ticket < weight(t) {
            return true;
        }
        ticket -= weight(t);
        false
    })?;
    Some(choices.swap_remove(i))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Task {
    Chat,
    Embeddings,
    Responses,
}

impl Task {
    fn accepts(self, target: &AiTarget) -> bool {
        let task = target.task.as_str();
        match self {
            Self::Chat => matches!(task, "" | "chat"),
            Self::Embeddings => target.provider == "openai" && matches!(task, "" | "embeddings"),
            // A pre-existing deployment must not gain a new endpoint on upgrade.
            Self::Responses => target.provider == "openai" && task == "responses",
        }
    }

    async fn decode(
        self,
        target: &AiTarget,
        response: Response,
        stream: bool,
        tools: Option<Box<responses::Tools>>,
    ) -> anyhow::Result<Response> {
        match self {
            Self::Responses => responses::decode(target, response, stream, tools).await,
            _ => adapters::decode(target, response, self == Self::Embeddings, stream).await,
        }
    }
}

fn match_model<'a>(
    snap: &'a Snapshot,
    route: &Route,
    peer: SocketAddr,
    alias: &str,
    task: Task,
) -> Result<Vec<&'a AiTarget>, StatusCode> {
    let mut choices = Vec::new();
    let mut status = StatusCode::NOT_FOUND;
    for t in snap
        .config
        .ai_targets
        .iter()
        .filter(|t| t.route_id == route.id && t.alias == alias)
    {
        if !snap.index.allows(&t.service_id, peer.ip()) {
            if status == StatusCode::NOT_FOUND {
                status = StatusCode::FORBIDDEN;
            }
        } else if !task.accepts(t) {
            status = StatusCode::BAD_REQUEST;
        } else {
            choices.push(t);
        }
    }
    if choices.is_empty() {
        Err(status)
    } else {
        Ok(choices)
    }
}

fn request_shape(input: &Value, task: Task) -> Option<(&str, bool)> {
    let model = input.get("model")?.as_str()?;
    let stream = match input.get("stream") {
        Some(v) => v.as_bool()?,
        None => false,
    };
    let valid_shape = match task {
        Task::Chat => input
            .get("messages")?
            .as_array()
            .is_some_and(|a| !a.is_empty()),
        Task::Embeddings | Task::Responses => {
            let value = input.get("input")?;
            (task != Task::Embeddings || !stream)
                && (value.as_str().is_some_and(|s| !s.is_empty())
                    || value.as_array().is_some_and(|a| !a.is_empty()))
        }
    };
    (valid_shape && !model.is_empty()).then_some((model, stream))
}

pub async fn forward(
    rt: &Runtime,
    shutdown: &tokio_util::sync::CancellationToken,
    snap: &Snapshot,
    route: &Route,
    req: Request,
    peer: SocketAddr,
    https: bool,
) -> Outcome {
    if req.uri().query().is_some() {
        return reject(StatusCode::BAD_REQUEST, "unsupported_query");
    }
    let allowed = crate::policy::consumer_models(&req, &snap.config);
    let request_id = req.extensions().get::<crate::web::RequestId>().copied();
    let task = match (req.method(), req.uri().path()) {
        (&Method::GET, "/v1/models") => return models(snap, route, peer, allowed),
        (&Method::POST, "/v1/chat/completions") => Task::Chat,
        (&Method::POST, "/v1/embeddings") => Task::Embeddings,
        (&Method::POST, "/v1/responses") => Task::Responses,
        (_, "/v1/models" | "/v1/chat/completions" | "/v1/embeddings" | "/v1/responses") => {
            return reject(StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed");
        }
        _ => return reject(StatusCode::NOT_FOUND, "unknown_endpoint"),
    };
    // Admit before reading any body. Hold the slot through downstream
    // completion, including streaming and client cancellation.
    let Ok(permit) = rt.ai_capacity.clone().try_acquire_owned() else {
        return reject(StatusCode::TOO_MANY_REQUESTS, "gateway_busy");
    };
    let input = match request::read(req).await {
        Ok(body) => body,
        Err(status) => return reject(status, "invalid_body"),
    };
    let Some((alias, stream)) = request_shape(&input, task) else {
        return reject(StatusCode::BAD_REQUEST, "invalid_request");
    };
    if !permitted(allowed, alias) {
        return reject(StatusCode::FORBIDDEN, "model_forbidden");
    }
    let mut choices = match match_model(snap, route, peer, alias, task) {
        Ok(list) => list,
        Err(status) => return reject(status, "model_unavailable"),
    };
    let mut trace = rt.ai.trace(request_id, &route.id, snap.revision);
    // Responses has a single wire protocol. Check its allowlist once, before
    // looking at provider capacity, credentials or per-deployment capabilities.
    let response_input = if task == Task::Responses {
        match responses::Input::parse(&input) {
            Ok(request) => Some(request),
            Err(_) => {
                for t in &choices {
                    trace.note(t, "unsupported", None, None);
                }
                return reject(StatusCode::BAD_REQUEST, "unsupported_request");
            }
        }
    } else {
        None
    };
    // Ordinary legacy deployments pay no second pass over the request body.
    // Filter before the draw so an incompatible primary neither consumes
    // quota nor prevents a capable lower-priority deployment from serving.
    if response_input.is_some() || choices.iter().any(|t| t.capabilities.is_some()) {
        let needed = capabilities::Required::from_input(task, stream, &input);
        choices.retain(|t| {
            if needed.compatible(t) {
                true
            } else {
                trace.note(t, "capability", None, None);
                false
            }
        });
        if choices.is_empty() {
            return reject(StatusCode::BAD_REQUEST, "capability_unavailable");
        }
    }
    let mut attempts = 0;
    let mut last: Option<(StatusCode, String, String, stats::Lease)> = None;
    let mut unavailable = false;
    let mut unsupported = false;
    while let Some(t) = take(&mut choices, |n| rand::thread_rng().gen_range(0..n)) {
        let Some((backend, _)) = snap.index.upstream(&snap.config, &t.service_id) else {
            return reject(StatusCode::SERVICE_UNAVAILABLE, "service_unavailable");
        };
        let service = backend.service;
        let Some(headers) = request::headers(t, service, stream, |name| std::env::var(name).ok())
        else {
            trace.note(t, "credentials", None, None);
            unavailable = true;
            continue;
        };
        // Never serialize a full body for each saturated deployment. The
        // second check commits the admission atomically after conversion.
        if let Err(block) = rt.ai.can_try(t) {
            trace.note(t, block.reason, None, block.cooldown_seconds);
            continue;
        }
        let encoded = match &response_input {
            Some(request) => request.encode(t),
            None => adapters::encode(t, &input, task == Task::Embeddings, stream),
        };
        let Ok((path, bytes)) = encoded else {
            // Shape checks depend on protocol, not on deployment credentials
            // or model names. Bound rejection work to one encode per protocol.
            trace.note(t, "unsupported", None, None);
            choices.retain(|candidate| {
                if candidate.provider == t.provider {
                    trace.note(candidate, "unsupported", None, None);
                    false
                } else {
                    true
                }
            });
            unsupported = true;
            continue;
        };
        let Some(mut next) = request::build(path, bytes, headers) else {
            return reject(StatusCode::BAD_GATEWAY, "invalid_provider_request");
        };
        if let Some(id) = request_id {
            next.headers_mut().insert("x-request-id", id.header());
        }
        let mut lease = match rt.ai.try_acquire(t) {
            Ok(lease) => lease,
            Err(block) => {
                trace.note(t, block.reason, None, block.cooldown_seconds);
                continue;
            }
        };
        if let Some((status, _, _, previous)) = last.take() {
            previous.finish(status.as_u16(), None);
        }
        attempts += 1;
        let (response, endpoint) =
            proxy::forward(&rt.client, &rt.pool, shutdown, backend, next, peer, https).await;
        let status = response.status();
        let failure = response.extensions().get::<proxy::Failure>().copied();
        if endpoint.is_empty()
            && let Some(local @ proxy::Failure("service_busy" | "no_healthy")) = failure
        {
            // Service admission and selection precede all network activity.
            // Keep the consumer's admission, but do not charge the deployment.
            trace.note(t, local.0, Some(status), None);
            lease.unattempted(local.0);
            let code = if local.0 == "service_busy" {
                "service_busy"
            } else {
                "provider_error"
            };
            let mut res = error(status, code);
            res.extensions_mut().insert(local);
            return (res, endpoint, service.id.clone(), None);
        }
        // Never replay a POST on a timeout, transport error, decode failure,
        // or after accepting a provider's stream.
        let retryable = matches!(
            status,
            StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE
        ) && failure.is_none()
            && !endpoint.is_empty()
            && !shutdown.is_cancelled();
        let cooldown = retryable.then(|| lease.backoff(response.headers()));
        let reason = if failure.is_some() {
            "transport_error"
        } else if status.is_success() {
            "provider_response"
        } else {
            "provider_error"
        };
        trace.note(t, reason, Some(status), cooldown);
        if retryable && attempts < MAX_ATTEMPTS && !choices.is_empty() {
            last = Some((status, endpoint, service.id.clone(), lease));
            continue;
        }
        // The decoder needs only the names and choice. Drop the original
        // function definitions, results and prompt before polling the reply.
        let tools = response_input.and_then(responses::Input::into_tools);
        drop(input);
        let mut result = if status.is_success() {
            task.decode(t, response, stream, tools)
                .await
                .unwrap_or_else(|cause| {
                    let mut res = error(StatusCode::BAD_GATEWAY, "invalid_provider_response");
                    if cause
                        .downcast_ref::<axum::Error>()
                        .is_some_and(proxy::is_idle_timeout)
                    {
                        res.extensions_mut().insert(proxy::Failure("idle_timeout"));
                    }
                    res
                })
        } else {
            let safe = if status.is_client_error() || status.is_server_error() {
                status
            } else {
                StatusCode::BAD_GATEWAY
            };
            error(safe, "provider_error")
        };
        if let Some(failure) = failure {
            result.extensions_mut().insert(failure);
        }
        return (
            result,
            endpoint,
            service.id.clone(),
            Some(lease.with_permit(permit)),
        );
    }
    if let Some((status, endpoint, service, lease)) = last {
        return (
            error(status, "provider_error"),
            endpoint,
            service,
            Some(lease.with_permit(permit)),
        );
    }
    if unsupported {
        reject(StatusCode::BAD_REQUEST, "unsupported_request")
    } else if unavailable {
        reject(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable")
    } else {
        reject(StatusCode::TOO_MANY_REQUESTS, "target_unavailable")
    }
}
