//! Read committed example points without running the writer's startup sweep.
//! No ledger strings apart from validated state and numeric revision may leave
//! this module. Finish has no proof of delivery or stream completion.

use super::*;
use serde_json::{Value, json};
use uuid::Uuid;

pub(super) fn run(args: &[String]) -> io::Result<()> {
    let (file, id) = match args {
        [file] => (file, None),
        [file, text] => {
            let id = Uuid::try_parse(text)
                .ok()
                .filter(|id| !id.is_nil() && text.len() == 36)
                .ok_or_else(|| io::Error::other("expected a nonzero hyphenated request UUID"))?;
            (file, Some(id))
        }
        _ => {
            return Err(io::Error::other(
                "usage: gatepine-credits inspect <database> [request-id]",
            ));
        }
    };
    let result = read(Path::new(file), id, now_ms).map_err(|e| {
        io::Error::other(match e.kind() {
            io::ErrorKind::NotFound => "credit ledger not found",
            io::ErrorKind::PermissionDenied => "credit ledger not readable",
            io::ErrorKind::InvalidData => "expected an absolute path to a valid demo credit ledger",
            _ => "cannot read credit ledger, check directory permissions, lock and format",
        })
    })?;
    // Serialize only after the entire read has succeeded and released its lock.
    println!("{result}");
    Ok(())
}

#[derive(Default)]
struct Counts {
    held: i64,
    spent: i64,
    released: i64,
    limited: i64,
    overdue: i64,
    next_deadline: Option<i64>,
    expired_pending: i64,
    expired_reported: i64,
    expired_success: i64,
    reports: i64,
    reported_499: i64,
    missing_usage: i64,
}

struct Entry {
    selected: bool,
    state: String,
    revision: String,
    started: i64,
    deadline: i64,
    reported: Option<i64>,
    status: Option<u16>,
    details: Option<String>,
}

// Match the existing "in:out:-" and "in:out:input:output" encodings.
// In particular, an explicit pair of zeros is a supplied usage record.
fn usage(details: &str) -> io::Result<bool> {
    fn number(s: &str) -> bool {
        !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()) && s.parse::<u64>().is_ok()
    }
    let mut parts = details.split(':');
    if !parts.next().is_some_and(number) || !parts.next().is_some_and(number) {
        return Err(invalid());
    }
    match (parts.next(), parts.next(), parts.next()) {
        (Some("-"), None, None) => Ok(false),
        (Some(a), Some(b), None) if number(a) && number(b) => Ok(true),
        _ => Err(invalid()),
    }
}

impl Counts {
    fn observe(&mut self, call: Entry, a: &Account, now: i64) -> io::Result<Option<Value>> {
        let revision = call.revision.parse::<u64>().map_err(|_| invalid())?;
        let supplied = call.details.as_deref().map(usage).transpose()?;
        if call.started < 0
            || call.started > a.last
            || call.started.checked_add(a.ttl) != Some(call.deadline)
            || call
                .reported
                .is_some_and(|t| t < call.started || t > a.last)
            || call.status.is_some_and(|s| !(100..=599).contains(&s))
            || call.status.is_some() != call.reported.is_some()
            || call.status.is_some() != supplied.is_some()
        {
            return Err(invalid());
        }
        let success = matches!(call.status, Some(200..=299));
        let on_time = call.reported.is_some_and(|t| t < call.deadline);
        match call.state.as_str() {
            "held" if call.status.is_none() => {
                self.held += 1;
                self.overdue += i64::from(call.deadline <= now);
                self.next_deadline =
                    Some(self.next_deadline.unwrap_or(i64::MAX).min(call.deadline));
            }
            "limited" if call.status.is_none() => self.limited += 1,
            "spent" if on_time && success => self.spent += 1,
            "released" if on_time && !success => self.released += 1,
            // Rollback can retire a hold even before its original deadline.
            "expired" if call.status.is_none() => self.expired_pending += 1,
            "expired" => {
                self.expired_reported += 1;
                self.expired_success += i64::from(success);
            }
            _ => return Err(invalid()),
        }
        self.reports += i64::from(call.status.is_some());
        self.reported_499 += i64::from(call.status == Some(499));
        self.missing_usage += i64::from(supplied == Some(false));
        Ok(call.selected.then(|| {
            json!({
                "found": true, "state": call.state, "revision": revision.to_string(),
                "startedAtMs": call.started, "deadlineMs": call.deadline,
                "reportedAtMs": call.reported, "status": call.status, "usagePresent": supplied,
            })
        }))
    }

    fn summary(&self, a: &Account, now: i64) -> io::Result<Value> {
        let expired = self.expired_pending + self.expired_reported;
        let rows = self.held + self.spent + self.released + self.limited + expired;
        let available = a.quota - self.held - self.spent;
        if rows > LIMIT || available < 0 {
            return Err(invalid());
        }
        Ok(json!({
            "version": 1, "rule": RULE, "checkedAtMs": now, "clockBehind": now < a.last,
            "quota": a.quota, "available": available, "records": rows, "recordLimit": LIMIT,
            "states": {
                "held": self.held, "spent": self.spent, "released": self.released,
                "expired": expired, "limited": self.limited,
            },
            "heldPastDeadline": self.overdue, "nextDeadlineMs": self.next_deadline,
            "expiredWithoutReport": self.expired_pending, "expiredWithReport": self.expired_reported,
            "expired2xx": self.expired_success, "reports": self.reports,
            "reported499": self.reported_499, "reportsMissingUsage": self.missing_usage,
        }))
    }
}

pub(super) fn read(
    file: &Path,
    request: Option<Uuid>,
    clock: impl FnOnce() -> io::Result<i64>,
) -> io::Result<Value> {
    let mut db = connect(file, Access::Inspect)?;
    let tx = db.transaction().map_err(io::Error::other)?;
    let a = account(&tx)?;
    let now = clock()?;
    let mut counts = Counts::default();
    let mut detail = None;
    let mut query = tx.prepare(
        "SELECT request_id IS ?1,state,revision,started_ms,deadline_ms,reported_ms,status,details
         FROM calls LIMIT ?2",
    ).map_err(io::Error::other)?;
    let rows = query
        .query_map(params![request.map(|id| id.to_string()), LIMIT + 1], |r| {
            Ok(Entry {
                selected: r.get(0)?,
                state: r.get(1)?,
                revision: r.get(2)?,
                started: r.get(3)?,
                deadline: r.get(4)?,
                reported: r.get(5)?,
                status: r.get(6)?,
                details: r.get(7)?,
            })
        })
        .map_err(io::Error::other)?;
    for row in rows {
        if let Some(found) = counts.observe(row.map_err(io::Error::other)?, &a, now)? {
            detail = Some(found);
        }
    }
    let mut result = counts.summary(&a, now)?;
    if request.is_some() {
        result["request"] = detail.unwrap_or_else(|| json!({"found":false}));
    }
    Ok(result)
}
