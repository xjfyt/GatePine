//! Shared configuration types. Paths and credential names refer to managed roots.
use serde::{Deserialize, Serialize};
#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Config {
    pub listeners: Vec<Listener>,
    pub services: Vec<Service>,
    pub routes: Vec<Route>,
    pub certificates: Vec<Certificate>,
    pub policies: Vec<Policy>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ai_targets: Vec<AiTarget>,
}

/// A deployment maps a stable public alias to one upstream on one AI route.
/// Credentials are provisioned externally and never serialized here.
#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct AiTarget {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<Vec<String>>,
    pub id: String,
    pub route_id: String,
    pub alias: String,
    pub provider: String,
    pub service_id: String,
    pub model: String,
    pub base_path: String,
    pub key_env: String,
    pub priority: u16,
    pub weight: u16,
    pub max_concurrency: u16,
    pub rpm: u32,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub task: String,
    #[serde(skip_serializing_if = "is_zero")]
    pub tpm: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Listener {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub trusted_proxies: Vec<String>,
    pub id: String,
    pub bind: String,
    pub port: u16,
    pub protocol: String,
    pub certificate_ids: Vec<String>,
    pub max_connections: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Service {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub health_host: String,
    #[serde(skip_serializing_if = "is_zero")]
    pub attempt_timeout_ms: u64,
    #[serde(skip_serializing_if = "is_zero")]
    pub max_in_flight: u32,
    #[serde(skip_serializing_if = "is_zero")]
    pub response_idle_ms: u64,
    pub note: String,
    pub allow_ips: Vec<String>,
    pub deny_ips: Vec<String>,
    pub llm: bool,
    pub id: String,
    pub protocol: String,
    pub endpoints: Vec<Endpoint>,
    pub health_path: String,
    pub timeout_ms: u64,
    pub retries: u8,
    pub preserve_host: bool,
    pub server_name: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Endpoint {
    #[serde(skip_serializing_if = "is_zero")]
    pub drain: bool,
    pub host: String,
    pub port: u16,
    pub weight: u16,
    pub backup: bool,
}

impl Endpoint {
    /// One name for validation, health across generations and sticky routing.
    /// DNS answers, weight and maintenance state never change this identity.
    pub(crate) fn identity(&self) -> (String, u16) {
        let host = self
            .host
            .parse::<std::net::IpAddr>()
            .map(|ip| ip.to_string())
            .unwrap_or_else(|_| self.host.to_ascii_lowercase());
        (host, self.port)
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum AffinitySource {
    ClientIp,
    Consumer,
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
pub struct Affinity {
    pub source: AffinitySource,
    pub sticky: bool,
}

// A derived struct also accepts positional arrays and a derived enum accepts
// object tags. The route contract requires a named object and a string source.
impl<'de> Deserialize<'de> for Affinity {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::{IntoDeserializer, MapAccess, Visitor, value::MapAccessDeserializer};

        struct Object;
        impl<'de> Visitor<'de> for Object {
            type Value = Affinity;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an affinity object")
            }

            fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Affinity, M::Error> {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Fields {
                    source: String,
                    #[serde(default)]
                    sticky: bool,
                }
                let fields = Fields::deserialize(MapAccessDeserializer::new(map))?;
                Ok(Affinity {
                    source: AffinitySource::deserialize(fields.source.into_deserializer())?,
                    sticky: fields.sticky,
                })
            }
        }
        deserializer.deserialize_map(Object)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Route {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub affinity: Option<Affinity>,
    #[serde(skip_serializing_if = "is_zero")]
    pub request_id: bool,
    #[serde(skip_serializing_if = "is_zero")]
    pub exact_path: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub canary_service_id: String,
    #[serde(skip_serializing_if = "is_zero")]
    pub canary_percent: u8,
    pub note: String,
    pub rewrite_prefix: String,
    pub redirect_code: u16,
    pub id: String,
    pub listener_id: String,
    pub host: String,
    pub path_prefix: String,
    pub methods: Vec<String>,
    pub headers: std::collections::BTreeMap<String, String>,
    pub query: std::collections::BTreeMap<String, String>,
    pub priority: i32,
    pub action: String,
    pub service_id: String,
    pub strip_prefix: bool,
    pub mount: String,
    pub spa: bool,
    pub redirect: String,
    pub policy_ids: Vec<String>,
    pub idle_seconds: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Certificate {
    pub id: String,
    pub cert_file: String,
    pub key_file: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Consumer {
    #[serde(skip_serializing_if = "is_zero")]
    pub max_concurrency: u32,
    #[serde(skip_serializing_if = "is_zero")]
    pub tpm: u32,
    pub id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub note: String,
    pub key_envs: Vec<String>,
    pub models: Vec<String>,
    pub rpm: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginBinding {
    pub id: String,
    pub timeout_ms: u32,
    pub credential: String,
    pub report: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Policy {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugin: Option<PluginBinding>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub consumers: Vec<Consumer>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub note: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub remove_request_headers: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub remove_response_headers: Vec<String>,
    pub deny_ips: Vec<String>,
    pub cors_origins: Vec<String>,
    pub cors_credentials: bool,
    pub cors_max_age: u32,
    pub cors_headers: Vec<String>,
    pub id: String,
    pub allow_ips: Vec<String>,
    pub rate_per_second: u32,
    pub max_body_bytes: usize,
    pub api_key_env: String,
    pub cors_origin: String,
    pub request_headers: std::collections::BTreeMap<String, String>,
    pub response_headers: std::collections::BTreeMap<String, String>,
}

fn is_zero<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}
