//! Simulated disk failures: a write lands half its bytes (or a sync fails) at
//! every possible step of a busy workload. Afterwards the database must open,
//! keep everything it reported as saved, and show no half-applied batch.
//! Run with: cargo test --release --features fault-injection
//! This simulates failed writes and syncs. It is not a real power cut.
#![cfg(feature = "fault-injection")]
use quill_core::{faults, Db, Output, Value};
use std::collections::BTreeMap;
use std::path::Path;

const KEY: &str = "a test passphrase, long enough";
const ROWS: usize = 20;
const BATCHES: i64 = 30;

fn rows_of(db: &Db) -> BTreeMap<i64, usize> {
    let Output::Rows { rows, .. } = db.exec("SELECT batch FROM t", &[]).unwrap() else {
        panic!("rows expected")
    };
    let mut seen = BTreeMap::new();
    for row in rows {
        let Value::Int(b) = row[0] else { panic!() };
        *seen.entry(b).or_insert(0) += 1;
    }
    seen
}

/// Returns the last batch reported as saved (-1 if none).
fn workload(db: &Db) -> i64 {
    let text = "x".repeat(300);
    let mut acked = -1;
    for b in 0..BATCHES {
        let rows: Vec<Vec<Value>> = (0..ROWS).map(|_| vec![b.into(), text.clone().into()]).collect();
        if db.exec_many("INSERT INTO t (batch, v) VALUES (?, ?)", &rows).is_err() {
            break;
        }
        acked = b;
        if b % 4 == 3 && db.exec("tidy", &[]).is_err() {
            break;
        }
    }
    acked
}

fn check(path: &Path, acked: i64, step: u64) {
    faults::fail_after(None);
    let db = Db::connect(path, KEY).unwrap_or_else(|e| panic!("step {step}: cannot reopen: {e}"));
    let seen = rows_of(&db);
    let newest = seen.keys().next_back().copied().unwrap_or(-1);
    assert!(newest >= acked, "step {step}: batch {acked} was saved but newest is {newest}");
    assert!(newest <= acked + 1, "step {step}: batch {newest} appeared from nowhere");
    for b in 0..=newest {
        assert_eq!(seen.get(&b), Some(&ROWS), "step {step}: batch {b} is missing or half applied");
    }
    // And it is still usable afterwards.
    db.exec("INSERT INTO t (batch, v) VALUES (?, ?)", &[(-1i64).into(), "after".into()]).unwrap();
}

#[test]
fn failed_writes_and_syncs_never_lose_saved_data() {
    let dir = std::env::temp_dir().join(format!("quill-faults-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let seed = dir.join("seed.quill");
    {
        let db = Db::connect(&seed, KEY).unwrap();
        db.exec("make t (batch int, v text)", &[]).unwrap();
        db.exec("index t batch", &[]).unwrap();
    }
    let steps = (0..160u64).chain((160..900).step_by(9));
    let mut failed = 0;
    for step in steps {
        let path = dir.join(format!("run{step}.quill"));
        std::fs::copy(&seed, &path).unwrap();
        let acked;
        {
            let db = Db::connect(&path, KEY).unwrap();
            faults::fail_after(Some(step));
            acked = workload(&db);
            faults::fail_after(None);
            if acked < BATCHES - 1 {
                failed += 1;
            }
        }
        check(&path, acked, step);
        let _ = std::fs::remove_file(&path);
    }
    assert!(failed > 100, "the failures should have hit the workload ({failed})");
    let _ = std::fs::remove_dir_all(&dir);
}
