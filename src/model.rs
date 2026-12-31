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
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub aggregate_paths: Vec<String>,
    #[serde(
        default,
        deserialize_with = "read_host_header",
        skip_serializing_if = "Option::is_none"
    )]
    pub host_header: Option<Box<HostHeader>>,
}

/// Bound literal request authorities and both caches to 253 hostname bytes,
/// a root dot, a colon and five decimal port digits.
pub(crate) const MAX_REQUEST_AUTHORITY_BYTES: usize = 260;

/// Business traffic only. Probe authority and TLS server name are independent.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "mode", rename_all = "camelCase", deny_unknown_fields)]
pub enum HostHeader {
    RequestName {},
    RequestAuthority {},
    Fixed { value: String },
}

// Allow omission, never null or the positional form of a tagged enum.
fn read_host_header<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Box<HostHeader>>, D::Error> {
    object(deserializer).map(Some)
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

// Derived structs also accept positional arrays. Read only named objects
// without losing duplicate-field errors in an intermediate JSON value.
fn object<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(de: D) -> Result<T, D::Error> {
    use serde::de::{MapAccess, Visitor, value::MapAccessDeserializer};
    use std::marker::PhantomData;

    struct Object<T>(PhantomData<T>);
    impl<'de, T: Deserialize<'de>> Visitor<'de> for Object<T> {
        type Value = T;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("an object")
        }

        fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<T, M::Error> {
            T::deserialize(MapAccessDeserializer::new(map))
        }
    }
    de.deserialize_map(Object(PhantomData))
}

impl<'de> Deserialize<'de> for Affinity {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::IntoDeserializer;
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Fields {
            source: String,
            #[serde(default)]
            sticky: bool,
        }
        let fields: Fields = object(deserializer)?;
        Ok(Affinity {
            source: AffinitySource::deserialize(fields.source.into_deserializer())?,
            sticky: fields.sticky,
        })
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Aggregate {
    pub timeout_ms: u64,
    pub sources: Vec<AggregateSource>,
}

impl Default for Aggregate {
    fn default() -> Self {
        Self {
            timeout_ms: 1000,
            sources: Vec::new(),
        }
    }
}

impl<'de> Deserialize<'de> for Aggregate {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Fields {
            #[serde(default = "timeout")]
            timeout_ms: u64,
            sources: Vec<AggregateSource>,
        }
        fn timeout() -> u64 {
            Aggregate::default().timeout_ms
        }
        let fields: Fields = object(deserializer)?;
        Ok(Self {
            timeout_ms: fields.timeout_ms,
            sources: fields.sources,
        })
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AggregateSource {
    pub name: String,
    pub service_id: String,
    pub path: String,
    pub required: bool,
}

impl<'de> Deserialize<'de> for AggregateSource {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Fields {
            name: String,
            service_id: String,
            path: String,
            #[serde(default = "required")]
            required: bool,
        }
        fn required() -> bool {
            AggregateSource::default().required
        }
        let fields: Fields = object(deserializer)?;
        Ok(Self {
            name: fields.name,
            service_id: fields.service_id,
            path: fields.path,
            required: fields.required,
        })
    }
}

impl Default for AggregateSource {
    fn default() -> Self {
        Self {
            name: String::new(),
            service_id: String::new(),
            path: String::new(),
            required: true,
        }
    }
}

// An absent field leaves the route unchanged. An explicit null is invalid.
fn read_aggregate<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Box<Aggregate>>, D::Error> {
    Box::<Aggregate>::deserialize(deserializer).map(Some)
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
    #[serde(
        default,
        deserialize_with = "read_aggregate",
        skip_serializing_if = "Option::is_none"
    )]
    pub aggregate: Option<Box<Aggregate>>,
    #[serde(skip_serializing_if = "is_zero")]
    pub redirect_keep_query: bool,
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

impl PluginBinding {
    pub(crate) fn effective_timeout_ms(&self) -> u64 {
        match self.timeout_ms {
            0 => 500,
            value => u64::from(value),
        }
    }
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
