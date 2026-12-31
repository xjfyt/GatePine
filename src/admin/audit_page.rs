//! Position-only cursors for the two independently retained audit stores.
use super::{Error, Shared};
use crate::{
    auth::{Auth, Identity},
    history::audit::{Event, Expired, Filter, Position, Source},
};
use axum::{
    Extension, Json,
    extract::{Query, State, rejection::QueryRejection},
    http::StatusCode,
};
use chrono::{DateTime, SecondsFormat};
use serde::Serialize;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;
use uuid::Uuid;

const CAPACITY: usize = 1024;
const LIFETIME: Duration = Duration::from_secs(600);

pub(super) struct Pages {
    readers: Arc<Semaphore>,
    cursors: Mutex<VecDeque<Cursor>>,
}

#[derive(Clone)]
struct Cursor {
    id: Uuid,
    binding: [u8; 32],
    started: Instant,
    position: Position,
}

// At most 160 KiB of cursor slots, with no strings or per-position heap
// allocations. Reserve lazily and never grow the deque beyond this budget.
const _: () = assert!(std::mem::size_of::<Cursor>() <= 160);

fn remember(cache: &mut VecDeque<Cursor>, cursor: Cursor) {
    if cache.capacity() == 0 {
        cache.reserve_exact(CAPACITY);
    }
    if cache.len() == CAPACITY {
        cache.pop_front();
    }
    cache.push_back(cursor);
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Page {
    items: Vec<Event>,
    cursor: String,
    next_cursor: Option<String>,
}

fn invalid() -> Error {
    Error(
        StatusCode::UNPROCESSABLE_ENTITY,
        "请检查审计筛选条件和分页参数".into(),
    )
}

fn expired() -> Error {
    Error(
        StatusCode::CONFLICT,
        "审计分页位置已失效，请刷新并从第一页重新查询".into(),
    )
}

fn busy() -> Error {
    Error(
        StatusCode::SERVICE_UNAVAILABLE,
        "审计查询暂不可用，请稍后重试".into(),
    )
}

fn text(value: &mut Option<String>, max_bytes: usize) -> Result<(), Error> {
    if let Some(value) = value {
        if value.chars().any(char::is_control) {
            return Err(invalid());
        }
        *value = value.trim().to_owned();
        if value.is_empty() || value.len() > max_bytes {
            return Err(invalid());
        }
    }
    Ok(())
}

fn time(value: &mut Option<String>) -> Result<(), Error> {
    if let Some(value) = value {
        let time = DateTime::parse_from_rfc3339(value).map_err(|_| invalid())?;
        if value.as_bytes().get(19) == Some(&b'.')
            && value.as_bytes()[20..]
                .iter()
                .take_while(|d| d.is_ascii_digit())
                .count()
                > 3
        {
            return Err(invalid());
        }
        *value = time.to_utc().to_rfc3339_opts(SecondsFormat::Millis, true);
        if value.len() != 24 {
            return Err(invalid());
        }
    }
    Ok(())
}

fn validate(filter: &mut Filter) -> Result<(), Error> {
    text(&mut filter.actor, 512)?;
    text(&mut filter.action, 128)?;
    text(&mut filter.q, 512)?;
    time(&mut filter.from)?;
    time(&mut filter.until)?;
    if !(1..=100).contains(&filter.limit)
        || filter.q.as_ref().is_some_and(|q| q.chars().count() > 128)
        || matches!((&filter.from, &filter.until), (Some(start), Some(end)) if start >= end)
    {
        return Err(invalid());
    }
    Ok(())
}

impl Pages {
    pub(super) fn new() -> Self {
        Self {
            readers: Arc::new(Semaphore::new(2)),
            cursors: Mutex::new(VecDeque::new()),
        }
    }

    fn locate(&self, filter: &Filter, actor: &Identity) -> Result<Cursor, Error> {
        // The cursor is omitted from serialization. No literal search text or
        // event contents are retained, and every page repeats authorization.
        let binding = actor.audit_binding(filter).map_err(|_| busy())?;
        let Some(value) = &filter.cursor else {
            return Ok(Cursor {
                id: Uuid::new_v4(),
                binding,
                started: Instant::now(),
                position: Position::default(),
            });
        };
        if value.len() != 32
            || !value
                .bytes()
                .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(invalid());
        }
        let id = Uuid::parse_str(value).map_err(|_| invalid())?;
        self.cursors
            .lock()
            .map_err(|_| busy())?
            .iter()
            .find(|entry| {
                entry.id == id && entry.binding == binding && entry.started.elapsed() < LIFETIME
            })
            .cloned()
            .ok_or_else(expired)
    }

    fn finish(&self, cursor: Cursor, mut items: Vec<Event>, limit: usize) -> Result<Page, Error> {
        items.sort_unstable_by(|a, b| b.marker.cmp(&a.marker));
        let more = items.len() > limit;
        items.truncate(limit);
        let mut cache = self.cursors.lock().map_err(|_| busy())?;
        let now = Instant::now();
        if now.duration_since(cursor.started) >= LIFETIME {
            return Err(expired());
        }
        cache.retain(|entry| entry.id != cursor.id && now.duration_since(entry.started) < LIFETIME);
        let id = cursor.id.simple().to_string();
        remember(&mut cache, cursor.clone());
        let next_cursor = if more {
            let mut next = cursor;
            next.position.before = items.last().map(|event| event.marker.clone());
            // Going back and forward in the same snapshot reuses positions.
            next.id = if let Some(index) = cache.iter().position(|entry| {
                entry.binding == next.binding
                    && entry.started == next.started
                    && entry.position == next.position
            }) {
                cache.remove(index).ok_or_else(busy)?.id
            } else {
                Uuid::new_v4()
            };
            let id = next.id.simple().to_string();
            remember(&mut cache, next);
            Some(id)
        } else {
            None
        };
        Ok(Page {
            items,
            cursor: id,
            next_cursor,
        })
    }
}

pub(super) async fn page(
    State(rt): Shared,
    Extension(auth): Extension<Arc<Auth>>,
    Extension(id): Extension<Arc<Identity>>,
    Extension(pages): Extension<Arc<Pages>>,
    query: Result<Query<Filter>, QueryRejection>,
) -> Result<Json<Page>, Error> {
    let Query(mut filter) = query.map_err(|_| invalid())?;
    validate(&mut filter)?;
    let mut cursor = pages.locate(&filter, &id)?;
    let permit = pages
        .readers
        .clone()
        .try_acquire_owned()
        .map_err(|_| busy())?;
    let limit = filter.limit;
    let (cursor, items) = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let mut items = Vec::new();
        if filter.includes(Source::Config) {
            items = rt.history.audit_page(&filter, &mut cursor.position)?;
        }
        if filter.includes(Source::Identity) {
            items.extend(auth.audit_page(&filter, &mut cursor.position)?);
        }
        Ok::<_, anyhow::Error>((cursor, items))
    })
    .await
    .map_err(|_| busy())?
    .map_err(|err| {
        if err.is::<Expired>() {
            expired()
        } else {
            busy()
        }
    })?;
    pages.finish(cursor, items, limit).map(Json)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cursor() -> Cursor {
        Cursor {
            id: Uuid::new_v4(),
            binding: [1; 32],
            started: Instant::now(),
            position: Position::default(),
        }
    }

    #[test]
    fn expiry_does_not_extend_when_revisiting_a_page() {
        let pages = Pages::new();
        let mut stale = cursor();
        stale.started -= LIFETIME;
        assert!(matches!(
            pages.finish(stale, Vec::new(), 10),
            Err(Error(StatusCode::CONFLICT, _))
        ));
        assert!(pages.cursors.lock().unwrap().is_empty());
    }

    #[test]
    fn old_positions_are_evicted_and_active_ones_are_reused() {
        let pages = Pages::new();
        let first = cursor();
        assert!(pages.finish(first.clone(), Vec::new(), 10).is_ok());
        for _ in 0..CAPACITY {
            assert!(pages.finish(cursor(), Vec::new(), 10).is_ok());
        }
        let mut cache = pages.cursors.lock().unwrap();
        assert_eq!(cache.len(), CAPACITY);
        assert!(cache.capacity() <= CAPACITY);
        assert!(!cache.iter().any(|entry| entry.id == first.id));
        let again = cache.pop_front().unwrap();
        drop(cache);
        assert!(pages.finish(again.clone(), Vec::new(), 10).is_ok());
        assert!(pages.finish(again.clone(), Vec::new(), 10).is_ok());
        let cache = pages.cursors.lock().unwrap();
        assert_eq!(cache.len(), CAPACITY);
        assert_eq!(cache.back().unwrap().id, again.id);
    }
}
