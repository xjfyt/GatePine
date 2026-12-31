//! Conditional retrieval and single byte ranges, following RFC 9110 sections
//! 13 and 14. Validators and ranges always refer to the selected representation.
use super::site::Asset;
use axum::{
    body::Body,
    http::{HeaderMap, StatusCode, header::*},
    response::{IntoResponse, Response},
};
use std::{
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
    io::{Seek, SeekFrom},
    os::unix::fs::MetadataExt,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::io::AsyncReadExt;
use tokio_util::io::ReaderStream;

struct Validators {
    tag: String,
    modified: Option<SystemTime>,
}

impl Validators {
    fn for_asset(asset: &Asset) -> Self {
        // Never treat a metadata-only identifier as byte-for-byte proof.
        let meta = &asset.meta;
        let mut hash = DefaultHasher::new();
        (
            meta.dev(),
            meta.ino(),
            meta.len(),
            meta.mtime(),
            meta.mtime_nsec(),
            meta.ctime(),
            meta.ctime_nsec(),
            asset.coding,
        )
            .hash(&mut hash);
        let tag = format!("W/\"{:x}\"", hash.finish());
        // HTTP dates have one second resolution. Ignore timestamps that
        // cannot be represented in HTTP-date, e.g. pre-epoch filesystem times.
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .filter(|t| t.as_secs() < 253_402_300_800)
            .map(|t| UNIX_EPOCH + Duration::from_secs(t.as_secs()));
        Self { tag, modified }
    }

    fn condition(&self, req: &HeaderMap) -> Option<StatusCode> {
        let date = |key| {
            req.get(key)?
                .to_str()
                .ok()
                .and_then(|s| httpdate::parse_http_date(s).ok())
        };
        if let Some(value) = req.get(IF_MATCH) {
            // This representation only has a weak entity tag.
            if value.to_str().map(str::trim).ok() != Some("*") {
                return Some(StatusCode::PRECONDITION_FAILED);
            }
        } else if let Some((modified, since)) = self.modified.zip(date(IF_UNMODIFIED_SINCE))
            && modified > since
        {
            return Some(StatusCode::PRECONDITION_FAILED);
        }
        if req.contains_key(IF_NONE_MATCH) {
            let matches = req
                .get_all(IF_NONE_MATCH)
                .iter()
                .filter_map(|h| h.to_str().ok())
                .flat_map(|h| h.split(','))
                .map(str::trim)
                .any(|v| v == "*" || v.strip_prefix("W/").unwrap_or(v) == &self.tag[2..]);
            if matches {
                return Some(StatusCode::NOT_MODIFIED);
            }
        } else if let Some((modified, since)) = self.modified.zip(date(IF_MODIFIED_SINCE))
            && modified <= since
        {
            return Some(StatusCode::NOT_MODIFIED);
        }
        None
    }

    fn range(&self, headers: &HeaderMap, length: u64) -> Result<Option<(u64, u64)>, ()> {
        if let Some(value) = headers.get(IF_RANGE) {
            let date = value
                .to_str()
                .ok()
                .and_then(|s| httpdate::parse_http_date(s).ok());
            if date.is_none() || self.modified != date {
                return Ok(None);
            }
        }
        let Some((unit, spec)) = headers
            .get(RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split_once('='))
        else {
            return Ok(None);
        };
        // Unsupported units and multipart ranges fall back to an ordinary 200.
        if !unit.eq_ignore_ascii_case("bytes")
            || spec.contains(',')
            || headers.get_all(RANGE).iter().count() > 1
        {
            return Ok(None);
        }
        let (from, through) = spec.trim().split_once('-').ok_or(())?;
        let last = length.checked_sub(1).ok_or(())?;
        let (first, end) = if from.is_empty() {
            let tail = through.parse().map_err(|_| ())?;
            (length.saturating_sub(tail), last)
        } else {
            let begin = from.parse().map_err(|_| ())?;
            let end = if through.is_empty() {
                last
            } else {
                last.min(through.parse().map_err(|_| ())?)
            };
            (begin, end)
        };
        if first > end {
            return Err(());
        }
        Ok(Some((first, end)))
    }
}

pub(super) fn respond(
    mut asset: Asset,
    headers: &HeaderMap,
    head: bool,
    slot: tokio::sync::SemaphorePermit<'static>,
) -> Result<Response, StatusCode> {
    let validators = Validators::for_asset(&asset);
    let mut response = Response::builder()
        .header(ETAG, &validators.tag)
        .header(CACHE_CONTROL, "no-cache")
        .header(X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(ACCEPT_RANGES, "bytes");
    if let Some(date) = validators.modified {
        response = response.header(LAST_MODIFIED, httpdate::fmt_http_date(date));
    }
    if let Some(status) = validators.condition(headers) {
        return response
            .status(status)
            .body(Body::empty())
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR);
    }
    let length = asset.meta.len();
    let range = if head {
        Ok(None)
    } else {
        validators.range(headers, length)
    };
    let count = match range {
        Ok(None) => length,
        Ok(Some((first, end))) => {
            response = response
                .status(StatusCode::PARTIAL_CONTENT)
                .header(CONTENT_RANGE, format!("bytes {first}-{end}/{length}"));
            asset
                .file
                .seek(SeekFrom::Start(first))
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            end - first + 1
        }
        Err(_) => {
            return Ok((
                StatusCode::RANGE_NOT_SATISFIABLE,
                [(CONTENT_RANGE, format!("bytes */{length}"))],
            )
                .into_response());
        }
    };
    if asset.coding != "identity" {
        response = response.header(CONTENT_ENCODING, asset.coding);
    }
    let body = if head || count == 0 {
        Body::empty()
    } else {
        use futures_util::{StreamExt, stream};
        let file = tokio::fs::File::from_std(asset.file);
        let reader = ReaderStream::with_capacity(file.take(count), 32 * 1024);
        Body::from_stream(stream::unfold(
            (reader, slot),
            |(mut reader, slot)| async move { reader.next().await.map(|chunk| (chunk, (reader, slot))) },
        ))
    };
    response
        .header(CONTENT_TYPE, asset.mime)
        .header(CONTENT_LENGTH, count)
        .body(body)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}
