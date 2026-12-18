//! Damaged files must be refused with an error, never panic and never return
//! changed data. Flips bits and truncates a real database at many places.
use quill_core::{Db, Output, Value};

const KEY: &str = "a test passphrase, long enough";

/// A small deterministic generator, so a failure can be replayed.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

fn dump(db: &Db) -> Result<Vec<Vec<Value>>, quill_core::Error> {
    match db.exec("SELECT * FROM t ORDER BY id", &[])? {
        Output::Rows { rows, .. } => Ok(rows),
        _ => unreachable!(),
    }
}

#[test]
fn damaged_files_are_refused_or_read_correctly() {
    let dir = std::env::temp_dir().join(format!("quill-fuzz-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let good = dir.join("good.quill");
    let expected;
    {
        let db = Db::connect(&good, KEY).unwrap();
        db.exec("make t (a int, b text)", &[]).unwrap();
        db.exec("index t a", &[]).unwrap();
        for chunk in 0..6i64 {
            let rows: Vec<Vec<Value>> =
                (0..400).map(|i| vec![(chunk * 400 + i).into(), format!("row {i}").into()]).collect();
            db.exec_many("INSERT INTO t (a, b) VALUES (?, ?)", &rows).unwrap();
            if chunk == 2 {
                db.exec("tidy", &[]).unwrap();
            }
        }
        expected = dump(&db).unwrap();
    }
    let original = std::fs::read(&good).unwrap();
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let (mut refused, mut intact) = (0, 0);
    for round in 0..120 {
        let mut bytes = original.clone();
        match round % 3 {
            0 => {
                let at = (rng.next() as usize) % bytes.len();
                bytes[at] ^= 1 << (rng.next() % 8);
            }
            1 => {
                let at = (rng.next() as usize) % bytes.len();
                let cut = 1 + (rng.next() as usize) % 5000;
                for b in bytes.iter_mut().skip(at).take(cut) {
                    *b = 0;
                }
            }
            _ => bytes.truncate((rng.next() as usize) % bytes.len()),
        }
        let path = dir.join(format!("bad{round}.quill"));
        std::fs::write(&path, &bytes).unwrap();
        // A panic fails the test; an error is the right answer.
        match Db::connect(&path, KEY).and_then(|db| dump(&db)) {
            Err(_) => refused += 1,
            Ok(rows) => {
                // Damage in unused space is harmless, but data must be exact.
                assert_eq!(rows, expected, "round {round}: damaged file gave different data");
                intact += 1;
            }
        }
        let _ = std::fs::remove_file(&path);
    }
    assert!(refused > 30, "most damage should be noticed ({refused} refused, {intact} intact)");
    let _ = std::fs::remove_dir_all(&dir);
}
