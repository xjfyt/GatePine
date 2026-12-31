//! Read the same runtime sources as GET /metrics, only at scrape time. The
//! field lists are deliberate allowlists: new JSON fields stay private.
use super::exportable_id;
use crate::{
    model::{Config, Service},
    pool::Pool,
    runtime::{Runtime, Snapshot},
};
use serde_json::Value;
use std::fmt::{Display, Write};

const SERVICE_LIMITS: usize = 256;
const NODES: usize = 1024;

fn family(text: &mut String, name: &str) {
    let kind = if name.ends_with("_total") {
        "counter"
    } else {
        "gauge"
    };
    writeln!(text, "# TYPE gatepine_{name} {kind}").unwrap();
}

fn scalar(text: &mut String, name: &str, value: impl Display) {
    family(text, name);
    writeln!(text, "gatepine_{name} {value}").unwrap();
}

fn globals(text: &mut String, stats: &Value, fields: &[(&str, &str)]) {
    for &(name, field) in fields {
        if let Some(value) = stats[field].as_u64() {
            scalar(text, name, value);
        }
    }
}

fn limits(pool: &Pool, config: &Config) -> (Value, usize) {
    let protected = config
        .services
        .iter()
        .filter(|s| s.max_in_flight != 0 || s.response_idle_ms != 0);
    let count = protected.clone().count();
    if count <= SERVICE_LIMITS {
        return (pool.service_limits(config), count);
    }
    // Bound JSON construction as well as output, even with many ACLs or
    // endpoints. The registry reads only ID and these two thresholds.
    let subset = Config {
        services: protected
            .take(SERVICE_LIMITS)
            .map(|s| Service {
                id: s.id.clone(),
                max_in_flight: s.max_in_flight,
                response_idle_ms: s.response_idle_ms,
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    };
    (pool.service_limits(&subset), count)
}

fn health(pool: &Pool, snapshot: &Snapshot) -> (Value, usize) {
    let services = &snapshot.config.services;
    let count = services.iter().map(|s| s.endpoints.len()).sum();
    if count <= NODES {
        return (pool.health(&snapshot.config, &snapshot.index), count);
    }
    // Keep the exact service and node prefix. Index::published holds the
    // scheduler groups by service position for this configuration generation.
    // Never construct the complete health JSON just to truncate it later.
    let mut prefix = Config::default();
    let mut left = NODES;
    for service in services {
        let n = left.min(service.endpoints.len());
        prefix.services.push(Service {
            id: service.id.clone(),
            endpoints: service.endpoints[..n].to_vec(),
            ..Default::default()
        });
        left -= n;
        if left == 0 {
            break;
        }
    }
    (pool.health(&prefix, &snapshot.index), count)
}

fn details(
    text: &mut String,
    (stats, count): (Value, usize),
    omitted: &str,
    nodes: bool,
    fields: &[(&str, &str)],
) {
    let mut previous = "";
    let mut index = 0;
    let entries: Vec<_> = stats
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| {
            let id = row["service"].as_str()?;
            if !super::super::valid_id(id) || !exportable_id(id) {
                return None;
            }
            if previous != id {
                previous = id;
                index = 0;
            }
            let node = nodes.then_some(index);
            index += 1;
            Some((id, node, row))
        })
        .collect();
    scalar(text, omitted, count - entries.len());
    // Prometheus text readers expect consecutive samples for each family.
    for &(name, field) in fields {
        family(text, name);
        for &(id, node, row) in &entries {
            let Some(value) = row[field]
                .as_u64()
                .or_else(|| row[field].as_bool().map(u64::from))
            else {
                continue;
            };
            write!(text, "gatepine_{name}{{service=\"{id}\"").unwrap();
            if let Some(node) = node {
                write!(text, ",node=\"{node}\"").unwrap();
            }
            if field == "responseIdleMs" {
                writeln!(text, "}} {}", value as f64 / 1000.0).unwrap();
            } else {
                writeln!(text, "}} {value}").unwrap();
            }
        }
    }
}

impl Runtime {
    pub(crate) fn prometheus(&self) -> String {
        let mut text = self.metrics.prometheus();
        let snapshot = self.snapshot();
        let (active, limit) = self.connections();
        scalar(&mut text, "ready", u8::from(snapshot.ready));
        scalar(&mut text, "config_revision", snapshot.revision);
        scalar(&mut text, "connections_active", active);
        scalar(&mut text, "connections_limit", limit);
        globals(
            &mut text,
            &self.client.pool_stats(),
            &[
                ("upstream_pool_capacity", "capacity"),
                ("upstream_pool_registered", "registered"),
                ("upstream_pool_reactors", "reactors"),
                ("upstream_pool_created_total", "created"),
                ("upstream_pool_evicted_total", "evicted"),
                ("upstream_pool_idle_limit", "idleLimit"),
                ("upstream_pool_reserve_capacity", "reserveCapacity"),
                ("upstream_pool_reserve_in_use", "reserveInUse"),
            ],
        );
        let plugins = self.plugins.metrics();
        scalar(&mut text, "plugin_enabled", u8::from(plugins.is_some()));
        if let Some(plugins) = plugins {
            globals(
                &mut text,
                &plugins,
                &[
                    ("plugin_concurrency_limit", "concurrencyLimit"),
                    ("plugin_in_flight", "inFlight"),
                    ("plugin_allowed_total", "allowed"),
                    ("plugin_denied_total", "denied"),
                    ("plugin_busy_total", "busy"),
                    ("plugin_unavailable_total", "unavailable"),
                    ("plugin_report_capacity", "reportCapacity"),
                    ("plugin_report_pending", "reportPending"),
                    ("plugin_report_acknowledged_total", "reportAcknowledged"),
                    ("plugin_report_failed_total", "reportFailed"),
                    ("plugin_report_retries_total", "reportRetries"),
                ],
            );
        }
        details(
            &mut text,
            limits(&self.pool, &snapshot.config),
            "service_limits_omitted",
            false,
            &[
                ("service_max_in_flight", "maxInFlight"),
                ("service_response_idle_seconds", "responseIdleMs"),
                ("service_in_flight", "inFlight"),
                ("service_rejected_total", "rejected"),
                ("service_idle_timeouts_total", "idleTimeouts"),
            ],
        );
        details(
            &mut text,
            health(&self.pool, &snapshot),
            "nodes_omitted",
            true,
            &[
                ("node_healthy", "healthy"),
                ("node_drain", "drain"),
                ("node_in_flight", "inFlight"),
            ],
        );
        text
    }
}
