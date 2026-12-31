//! Read optional renewal receipts on the admin blocking pool. Only a strict
//! allow-list is ever projected into a certificate response. No scan or watch
//! thread is needed and an invalid receipt cannot disable live TLS.
use super::files;
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum State {
    Checking,
    NotDue,
    Unchanged,
    Deployed,
    Failed,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Problem {
    Access,
    Metadata,
    Issue,
    Inspect,
    Import,
    Preview,
    Publish,
    TlsRollback,
    RollbackUnconfirmed,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Receipt {
    version: u8,
    id: String,
    status: State,
    attempted_at: String,
    warning: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_success_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_verified_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_check_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error_code: Option<Problem>,
}

fn read(dir: &Path, id: &str) -> Result<Value> {
    ensure!(dir.is_absolute());
    let bytes = files::read(dir, &format!("{id}.json"), 1024)?;
    let receipt: Receipt = serde_json::from_slice(&bytes)?;
    ensure!(receipt.id == id && receipt.version == 1);
    ensure!((receipt.status == State::Failed) == receipt.error_code.is_some());
    if matches!(
        receipt.status,
        State::NotDue | State::Unchanged | State::Deployed
    ) {
        ensure!(receipt.revision.is_some() && receipt.last_success_at.is_some());
        if receipt.status != State::NotDue {
            ensure!(receipt.last_verified_at == receipt.last_success_at);
        }
    }
    for time in [
        Some(&receipt.attempted_at),
        receipt.last_success_at.as_ref(),
        receipt.last_verified_at.as_ref(),
        receipt.next_check_at.as_ref(),
    ]
    .into_iter()
    .flatten()
    {
        ensure!(time.len() == 20 && time.ends_with('Z'));
        chrono::DateTime::parse_from_rfc3339(time)?;
    }
    Ok(serde_json::to_value(receipt)?)
}

fn attach(root: &Path, rows: &mut [Value]) {
    for row in rows {
        if let Some(id) = row["id"].as_str() {
            row["renewal"] = read(root, id).unwrap_or_else(|_| json!({"status":"unavailable"}));
        }
    }
}

pub(super) fn enrich(rows: &mut [Value]) {
    if let Some(dir) = std::env::var_os("GATEPINE_RENEWAL_DIR").filter(|v| !v.is_empty()) {
        attach(&PathBuf::from(dir), rows);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn valid() -> Value {
        json!({"version":1,"status":"deployed","id":"demo","revision":7,
            "attemptedAt":"2027-01-01T00:00:00Z","warning":false,
            "lastVerifiedAt":"2027-01-01T00:01:00Z","lastSuccessAt":"2027-01-01T00:01:00Z",
            "nextCheckAt":"2027-01-01T12:01:00Z"})
    }

    #[test]
    fn missing_invalid_or_replaced_receipts_do_not_hide_other_certificates() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("demo.json");
        fs::write(&path, valid().to_string()).unwrap();
        let mut rows = [json!({"id":"demo"}), json!({"id":"missing"})];
        attach(temp.path(), &mut rows);
        assert_eq!(rows[0]["renewal"], valid());
        assert_eq!(rows[1]["renewal"], json!({"status":"unavailable"}));
        for (field, value) in [
            ("id", json!("another")),
            ("lastVerifiedAt", Value::Null),
            ("revision", Value::Null),
            ("status", json!("failed")),
            ("version", json!(2)),
            ("attemptedAt", json!("bogus")),
            ("errorCode", json!("private message")),
            ("source", json!("arbitrary file")),
        ] {
            let mut candidate = valid();
            candidate[field] = value;
            fs::write(&path, candidate.to_string()).unwrap();
            attach(temp.path(), &mut rows);
            assert_eq!(rows[0]["renewal"], json!({"status":"unavailable"}));
        }
        fs::write(&path, format!("{}{}", valid(), " ".repeat(1024))).unwrap();
        assert!(read(temp.path(), "demo").is_err());
        fs::remove_file(&path).unwrap();
        #[cfg(unix)]
        {
            fs::write(temp.path().join("other"), valid().to_string()).unwrap();
            std::os::unix::fs::symlink("other", &path).unwrap();
            assert!(read(temp.path(), "demo").is_err());
        }
    }
}
