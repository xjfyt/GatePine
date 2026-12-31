//! Exercise the operator command without a gateway, socket or real account.
use rusqlite::{Connection, TransactionBehavior};
use serde_json::{Value, json};
use std::{
    ffi::OsStr,
    fs,
    os::unix::{
        ffi::OsStrExt,
        fs::{PermissionsExt, symlink},
    },
    path::{Path, PathBuf},
    process::{Command, Output},
};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_gatepine-credits");

fn path() -> (TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let file = dir
        .path()
        .canonicalize()
        .unwrap()
        .join("private-demo.sqlite");
    (dir, file)
}

fn inspect(file: &Path, args: &[&str]) -> Output {
    Command::new(BIN)
        .env_clear()
        .arg("inspect")
        .arg(file)
        .args(args)
        .output()
        .unwrap()
}

fn failed(output: Output) {
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(!output.stderr.is_empty());
    let error = String::from_utf8_lossy(&output.stderr);
    for marker in ["private-", "invalid-token", ".sqlite"] {
        assert!(!error.contains(marker));
    }
}

#[test]
fn inspect_rejects_missing_foreign_and_invalid_files_without_initialization() {
    let (_dir, file) = path();
    failed(inspect(&file, &[]));
    assert!(!file.exists());
    failed(inspect(&file, &["invalid-token"]));
    failed(inspect(&file, &["00000000-0000-0000-0000-000000000000"]));
    failed(inspect(Path::new(OsStr::from_bytes(b"private-\xff")), &[]));
    failed(inspect(Path::new("private-relative.sqlite"), &[]));
    failed(inspect(&file, &["one", "two"]));
    fs::write(&file, b"private-account").unwrap();
    failed(inspect(&file, &[]));
    assert_eq!(fs::read(&file).unwrap(), b"private-account");
    fs::remove_file(&file).unwrap();
    let foreign = Connection::open(&file).unwrap();
    foreign
        .execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE other(id INTEGER);")
        .unwrap();
    drop(foreign);
    let before = fs::read(&file).unwrap();
    failed(inspect(&file, &[]));
    assert_eq!(fs::read(&file).unwrap(), before);
    assert_eq!(fs::read_dir(file.parent().unwrap()).unwrap().count(), 1);
}

#[test]
fn a_locked_ledger_never_returns_an_empty_or_partial_report() {
    let (_dir, file) = path();
    let init = Command::new(BIN)
        .env_clear()
        .arg("init")
        .arg(&file)
        .args(["private-policy", "private-owner", "4", "3600"])
        .output()
        .unwrap();
    assert!(init.status.success());
    let mut writer = Connection::open(&file).unwrap();
    let tx = writer
        .transaction_with_behavior(TransactionBehavior::Exclusive)
        .unwrap();
    failed(inspect(&file, &[]));
    tx.rollback().unwrap();
    let output = inspect(&file, &[]);
    assert!(output.status.success());
    let info: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(info["records"], 0);
    assert_eq!(info["available"], 4);
    assert_eq!(info["nextDeadlineMs"], Value::Null);
    assert_eq!(
        info["states"],
        json!({"held":0,"spent":0,"released":0,"expired":0,"limited":0})
    );
}

#[test]
fn summary_is_one_json_line_and_does_not_disclose_identifiers() {
    let (dir, file) = path();
    let init = Command::new(BIN)
        .env_clear()
        .arg("init")
        .arg(&file)
        .args(["private-policy", "private-owner", "4", "3600"])
        .output()
        .unwrap();
    assert!(init.status.success());
    let link = file.with_extension("link");
    symlink(&file, &link).unwrap();
    failed(inspect(&link, &[]));
    let id = "00000000-0000-4000-8000-000000000001";
    Connection::open(&file).unwrap().execute(
        "INSERT INTO calls VALUES(?1,'1','private-policy','private-site','GET',1,3600001,'held',NULL,NULL,NULL)",
        [id],
    ).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o400)).unwrap();
    let before = fs::read(&file).unwrap();
    for args in [&[][..], &[id], &["00000000-0000-4000-8000-000000000002"]] {
        let reply = inspect(&file, args);
        assert!(reply.status.success() && reply.stderr.is_empty());
        let text = String::from_utf8(reply.stdout).unwrap();
        assert_eq!(text.lines().count(), 1);
        assert!(!text.contains("private-") && !text.contains("00000000-"));
        let report: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(report["version"], 1);
        assert_eq!(report["quota"], 4);
        assert_eq!(report["available"], 3);
        assert_eq!(report["heldPastDeadline"], 1);
        match args.first() {
            None => assert!(report.get("request").is_none()),
            Some(&request) if request == id => assert_eq!(report["request"]["state"], "held"),
            _ => assert_eq!(report["request"], json!({"found":false})),
        }
    }
    assert_eq!(fs::read(&file).unwrap(), before);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
    failed(inspect(&file, &[]));
}
