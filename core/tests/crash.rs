//! Kills a writing process at random moments, then checks that every change it
//! reported as saved is still there and no batch is half applied.
//! This covers crashes of the program, not power cuts.
use quill_core::{Db, Output, Role, Value};
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::time::Duration;

const KEY: &str = "a test passphrase, long enough";
const ROWS: usize = 10;

/// Does nothing unless started by the test below.
#[test]
fn child_writer() {
    let Ok(path) = std::env::var("QUILL_CRASH_DB") else {
        return;
    };
    let start: i64 = std::env::var("QUILL_CRASH_FROM").unwrap().parse().unwrap();
    let db = Db::connect(path, KEY).unwrap();
    let mut batch = start;
    loop {
        let rows: Vec<Vec<Value>> = (0..ROWS).map(|_| vec![batch.into()]).collect();
        db.exec_many("put t batch = ?", &rows).unwrap();
        if batch % 11 == 0 {
            db.exec("tidy", &[]).unwrap();
        }
        println!("\nsaved {batch}");
        std::io::stdout().flush().unwrap();
        batch += 1;
    }
}

#[test]
fn nothing_saved_is_lost_when_killed() {
    let dir = std::env::temp_dir().join(format!("quill-crash-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("app.quill");
    {
        let db = Db::connect(&path, KEY).unwrap();
        db.exec("make t (batch int)", &[]).unwrap();
        db.exec("index t batch", &[]).unwrap();
    }
    let (mut saved, mut next) = (Vec::new(), 0i64);
    for round in 0..100u64 {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["child_writer", "--exact", "--nocapture"])
            .env("QUILL_CRASH_DB", &path)
            .env("QUILL_CRASH_FROM", next.to_string())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        let reader = std::thread::spawn(move || {
            out.lines()
                .map_while(Result::ok)
                .filter_map(|line| line.strip_prefix("saved ")?.parse::<i64>().ok())
                .collect::<Vec<_>>()
        });
        std::thread::sleep(Duration::from_millis(20 + (round * 37) % 130));
        child.kill().unwrap();
        child.wait().unwrap();
        saved.extend(reader.join().unwrap());

        let db = Db::connect(&path, KEY).expect("must open after a crash");
        let rows = |batch: i64| match db.run("find t when batch = ?", &[batch.into()], Role::Read) {
            Ok(Output::Rows { rows, .. }) => rows.len(),
            other => panic!("{other:?}"),
        };
        for &batch in &saved {
            assert_eq!(rows(batch), ROWS, "saved batch {batch} lost, round {round}");
        }
        // Anything after the last report is all there or not there at all.
        let mut batch = saved.last().map_or(0, |b| b + 1).max(next);
        while rows(batch) != 0 {
            assert_eq!(rows(batch), ROWS, "half a batch, round {round}");
            saved.push(batch);
            batch += 1;
        }
        next = batch;
    }
    assert!(saved.len() > 50, "the writer barely ran: {}", saved.len());
    std::fs::remove_dir_all(dir).unwrap();
}
