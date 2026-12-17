//! The same durable workload on Quill (encrypted) and SQLite (not encrypted).
use quill_core::{Db, Role, Value, Vault};
use rusqlite::Connection;
use std::time::Instant;

const SINGLE: i64 = 1_000;
const BATCHED: i64 = 50_000;
const LOOKUPS: i64 = 50_000;

fn timed(name: &str, count: i64, work: impl FnOnce()) {
    let start = Instant::now();
    work();
    let per_second = count as f64 / start.elapsed().as_secs_f64();
    println!("{name:<28}{per_second:>14.0} per second");
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Use a real disk: a memory-backed temp folder would hide the cost of syncing.
    let dir = std::env::current_dir()?.join("bench-data");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;

    let quill = Db::open(&Vault::open(
        dir.join("quill"),
        b"benchmark passphrase only",
    )?)?;
    quill.run_typed("make t (k int, v text)", &[], Role::Admin)?;
    quill.run_typed("index t k", &[], Role::Admin)?;

    let mut lite = Connection::open(dir.join("sqlite.db"))?;
    lite.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;
         CREATE TABLE t (id INTEGER PRIMARY KEY, k INTEGER, v TEXT);
         CREATE INDEX t_k ON t (k);",
    )?;

    let text = "x".repeat(64);
    let put = "put t k = ?, v = ?";
    let insert = "INSERT INTO t (k, v) VALUES (?1, ?2)";
    let row = |i: i64| [Value::Int(i), Value::Text(text.clone())];

    println!("Quill");
    timed("  single durable inserts", SINGLE, || {
        for i in 0..SINGLE {
            quill.run(put, &row(i), Role::Write).unwrap();
        }
    });
    timed("  inserts in batches", BATCHED, || {
        for start in (SINGLE..SINGLE + BATCHED).step_by(1000) {
            let rows: Vec<_> = (start..start + 1000).map(row).collect();
            let batch: Vec<(&str, &[Value])> = rows.iter().map(|r| (put, &r[..])).collect();
            quill.batch(&batch, Role::Write, false).unwrap();
        }
    });
    timed("  indexed lookups", LOOKUPS, || {
        for i in 0..LOOKUPS {
            quill
                .run("find t when k = ?", &[Value::Int(i)], Role::Read)
                .unwrap();
        }
    });

    println!("SQLite");
    timed("  single durable inserts", SINGLE, || {
        for i in 0..SINGLE {
            lite.prepare_cached(insert)
                .unwrap()
                .execute((i, &text))
                .unwrap();
        }
    });
    timed("  inserts in batches", BATCHED, || {
        for start in (SINGLE..SINGLE + BATCHED).step_by(1000) {
            let tx = lite.transaction().unwrap();
            for i in start..start + 1000 {
                tx.prepare_cached(insert)
                    .unwrap()
                    .execute((i, &text))
                    .unwrap();
            }
            tx.commit().unwrap();
        }
    });
    timed("  indexed lookups", LOOKUPS, || {
        for i in 0..LOOKUPS {
            let mut query = lite
                .prepare_cached("SELECT id, k, v FROM t WHERE k = ?1")
                .unwrap();
            let found: Vec<(i64, i64, String)> = query
                .query_map([i], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            assert_eq!(found.len(), 1);
        }
    });

    std::fs::remove_dir_all(&dir)?;
    Ok(())
}
