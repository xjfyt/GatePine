//! A bounded receipt ledger. A committed receipt and its revision share one
//! transaction, so a lost HTTP response cannot turn a commit into a failure.
use super::*;
use rusqlite::Transaction;
use serde::{Deserialize, Deserializer};

const RECEIPTS: usize = 5_000;

#[derive(Clone, Debug)]
pub struct OperationId(String);

impl OperationId {
    pub fn parse(id: String) -> Result<Self> {
        ensure!(
            id.len() == 32
                && id
                    .bytes()
                    .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f')),
            "operationId 须为 32 位小写十六进制字符"
        );
        Ok(Self(id))
    }

    pub fn present<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Self>, D::Error> {
        Self::parse(String::deserialize(d)?)
            .map(Some)
            .map_err(serde::de::Error::custom)
    }
}

#[derive(Debug)]
pub struct DuplicateOperation;
impl fmt::Display for DuplicateOperation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "操作标识已使用，请核对原操作结果")
    }
}
impl std::error::Error for DuplicateOperation {}

pub(super) fn initialize(tx: &Transaction<'_>) -> Result<()> {
    // Additive schema change. Older binaries can still open the revision store.
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS operations (
           id INTEGER PRIMARY KEY,
           actor TEXT NOT NULL,
           operation TEXT NOT NULL,
           revision INTEGER CHECK (revision IS NULL OR revision >= 0),
           UNIQUE(actor,operation)
         ) STRICT;
         CREATE INDEX IF NOT EXISTS finished_operations ON operations(id) WHERE revision IS NOT NULL;"
    )?;
    Ok(())
}

fn prune(tx: &Transaction<'_>) -> Result<()> {
    // Never evict a pending receipt. Keep the newest accepted terminal records.
    tx.execute(
        "DELETE FROM operations WHERE revision IS NOT NULL AND id <=
         (SELECT id FROM operations WHERE revision IS NOT NULL ORDER BY id DESC LIMIT 1 OFFSET ?1)",
        [RECEIPTS],
    )?;
    Ok(())
}

pub(super) fn finish(
    tx: &Transaction<'_>,
    actor: &str,
    op: &OperationId,
    revision: u64,
) -> Result<()> {
    ensure!(
        tx.execute(
            "UPDATE operations SET revision=?3 WHERE actor=?1 AND operation=?2 AND revision IS NULL",
            params![actor, op.0, revision],
        )? == 1,
        "操作记录已结束或不存在"
    );
    prune(tx)
}

#[derive(Debug, PartialEq)]
pub enum Receipt {
    Missing,
    Pending,
    Failed,
    Committed(u64),
}

impl History {
    /// Called only after taking the exclusive instance lock, before accepting
    /// requests. A pending row left by an earlier process has no matching commit.
    pub fn recover_operations(&self) -> Result<()> {
        let mut conn = self.db()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE operations SET revision=0 WHERE revision IS NULL",
            [],
        )?;
        prune(&tx)?;
        tx.commit()?;
        Ok(())
    }

    pub fn begin_operation(&self, actor: &str, op: &OperationId) -> Result<()> {
        let inserted = self.db()?.execute(
            "INSERT INTO operations(actor,operation) VALUES(?1,?2) ON CONFLICT(actor,operation) DO NOTHING",
            params![actor, op.0],
        )?;
        if inserted == 0 {
            return Err(DuplicateOperation.into());
        }
        Ok(())
    }

    pub fn fail_operation(&self, actor: &str, op: &OperationId) -> Result<()> {
        let mut conn = self.db()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        finish(&tx, actor, op, 0)?;
        tx.commit()?;
        Ok(())
    }

    pub fn receipt(&self, actor: &str, op: &OperationId) -> Result<Receipt> {
        let rev: Option<Option<u64>> = self
            .db()?
            .query_row(
                "SELECT revision FROM operations WHERE actor=?1 AND operation=?2",
                params![actor, op.0],
                |row| row.get(0),
            )
            .optional()?;
        Ok(match rev {
            None => Receipt::Missing,
            Some(None) => Receipt::Pending,
            Some(Some(0)) => Receipt::Failed,
            Some(Some(n)) => Receipt::Committed(n),
        })
    }
}
