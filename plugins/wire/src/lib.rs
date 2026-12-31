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
