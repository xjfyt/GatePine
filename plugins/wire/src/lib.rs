//! GatePine v1. Each connection carries one request and one correlated reply.
//! Never include raw payloads in errors. Authorization input may contain a secret.
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::io;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use uuid::Uuid;

pub const VERSION: u8 = 1;
pub const MAX_FRAME: usize = 16 * 1024;

/// Intentionally does not implement Debug or Clone.
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Request {
    Authorize(Authorize),
    Finish(Finish),
}

/// SDK-only dispatch. Keep the gateway's Request and Reply exhaustive and
/// separate from the one-shot operator check. Use one tagged decode per RPC.
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum Incoming {
    Authorize(Authorize),
    Finish(Finish),
    Describe { version: u8 },
}

/// Static settings that a plugin asks the operator to check before binding it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Capabilities {
    #[serde(deserialize_with = "variant_name")]
    pub credential: Credential,
    pub requires_consumer: bool,
    #[serde(deserialize_with = "variant_name")]
    pub report: ReportMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Credential {
    None,
    Bearer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ReportMode {
    Disabled,
    Optional,
    Required,
}

/// The only response accepted for a describe request. No free-form strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Description {
    pub version: u8,
    pub max_frame_bytes: usize,
    pub max_concurrent: usize,
    pub deadline_ms: u64,
    pub authorize: bool,
    #[serde(deserialize_with = "object")]
    pub capabilities: Capabilities,
}

impl Description {
    /// Require named fields even when a JSON array has the right length.
    pub async fn read(reader: &mut (impl AsyncRead + Unpin)) -> io::Result<Self> {
        #[derive(Deserialize)]
        #[serde(transparent)]
        struct Response(#[serde(deserialize_with = "object")] Description);
        Ok(read_frame::<Response>(reader).await?.0)
    }

    /// Serialize the validated fields, never forward the received bytes.
    pub fn to_json(&self) -> io::Result<String> {
        serde_json::to_string(self).map_err(|_| invalid())
    }
}

// Derived Serde structs can also be positional arrays and unit variants can
// be one-key objects. The inspection protocol only accepts JSON objects with
// named fields and string tags. Keep the original map so duplicates still fail.
fn object<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(input: D) -> Result<T, D::Error> {
    use serde::de::{MapAccess, Visitor, value::MapAccessDeserializer};
    use std::{fmt, marker::PhantomData};

    struct Object<T>(PhantomData<T>);
    impl<'de, T: Deserialize<'de>> Visitor<'de> for Object<T> {
        type Value = T;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a JSON object")
        }

        fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<T, M::Error> {
            T::deserialize(MapAccessDeserializer::new(map))
        }
    }
    input.deserialize_map(Object(PhantomData))
}

fn variant_name<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    input: D,
) -> Result<T, D::Error> {
    T::deserialize(serde::de::value::StringDeserializer::new(
        String::deserialize(input)?,
    ))
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Authorize {
    pub version: u8,
    pub request_id: Uuid,
    pub revision: u64,
    pub policy: String,
    pub route: String,
    pub method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub consumer_policy: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub consumer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bearer: Option<String>,
    pub report: bool,
}

/// Exactly the metadata needed to correlate the terminal HTTP observation.
/// A missing usage record is unknown, even on a successful HTTP response.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Finish {
    pub version: u8,
    pub request_id: Uuid,
    pub revision: u64,
    pub policy: String,
    pub route: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub consumer_policy: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub consumer: Option<String>,
    pub status: u16,
    pub bytes_in: u64,
    pub bytes_out: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Reply {
    pub version: u8,
    pub request_id: Uuid,
    pub action: Action,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Action {
    Allow,
    Unauthorized,
    Forbidden,
    Limited,
    Ack,
}

impl Request {
    pub fn version(&self) -> u8 {
        match self {
            Self::Authorize(a) => a.version,
            Self::Finish(f) => f.version,
        }
    }

    pub fn request_id(&self) -> Uuid {
        match self {
            Self::Authorize(a) => a.request_id,
            Self::Finish(f) => f.request_id,
        }
    }

    pub fn reply(&self, action: Action) -> Reply {
        Reply {
            version: VERSION,
            request_id: self.request_id(),
            action,
        }
    }
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid plugin frame")
}

/// Validate the big-endian payload size before allocating.
pub async fn read_frame<T: DeserializeOwned>(
    reader: &mut (impl AsyncRead + Unpin),
) -> io::Result<T> {
    let len = reader.read_u32().await? as usize;
    if !(1..=MAX_FRAME).contains(&len) {
        return Err(invalid());
    }
    let mut bytes = vec![0; len];
    reader.read_exact(&mut bytes).await?;
    serde_json::from_slice(&bytes).map_err(|_| invalid())
}

struct Buffer(Vec<u8>);

impl io::Write for Buffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_FRAME - self.0.len() {
            return Err(invalid());
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Serialize within the frame limit before writing anything to the connection.
pub async fn write_frame<T: Serialize>(
    writer: &mut (impl AsyncWrite + Unpin),
    value: &T,
) -> io::Result<()> {
    let mut bytes = Buffer(Vec::with_capacity(256));
    serde_json::to_writer(&mut bytes, value).map_err(|_| invalid())?;
    writer.write_u32(bytes.0.len() as u32).await?;
    writer.write_all(&bytes.0).await?;
    writer.flush().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{from_str, to_string};

    #[test]
    fn sdk_reads_the_original_business_frames_byte_for_byte() {
        for sample in [
            r#"{"kind":"authorize","version":1,"requestId":"00000000-0000-0000-0000-000000000001","revision":4,"policy":"auth","route":"site","method":"GET","report":false}"#,
            r#"{"kind":"finish","version":1,"requestId":"00000000-0000-0000-0000-000000000002","revision":4,"policy":"meter","route":"site","consumerPolicy":"keys","consumer":"desk","status":200,"bytesIn":0,"bytesOut":8}"#,
        ] {
            let request = from_str::<Request>(sample).unwrap();
            let incoming = from_str::<Incoming>(sample).unwrap();
            assert_eq!(to_string(&request).unwrap(), sample);
            assert_eq!(to_string(&incoming).unwrap(), sample);
        }
    }

    #[test]
    fn describe_has_no_business_fields_or_business_reply() {
        let request = to_string(&Incoming::Describe { version: VERSION }).unwrap();
        assert_eq!(request, r#"{"kind":"describe","version":1}"#);
        assert!(from_str::<Request>(&request).is_err());
        for malformed in [
            r#"{"kind":"describe","version":1,"report":true}"#,
            r#"{"kind":"describe","version":1,"requestId":"bad"}"#,
            r#"{"kind":"describe","version":1,"version":1}"#,
            r#"{"kind":"describe","kind":"authorize","version":1}"#,
            r#"{"kind":"describe"}"#,
        ] {
            assert!(from_str::<Incoming>(malformed).is_err());
        }
        let reply = Description {
            version: VERSION,
            max_frame_bytes: MAX_FRAME,
            max_concurrent: 12,
            deadline_ms: 1000,
            authorize: true,
            capabilities: Capabilities {
                credential: Credential::None,
                requires_consumer: false,
                report: ReportMode::Optional,
            },
        };
        let json = reply.to_json().unwrap();
        assert_eq!(from_str::<Description>(&json).unwrap(), reply);
        assert!(from_str::<Reply>(&json).is_err());
    }
}
