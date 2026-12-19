use quill_core::{Db, Error, Output, Role, Value, Vault};
use std::fs;
use std::path::{Path, PathBuf};

/// A database path in a fresh folder of its own.
fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("quill-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    d.join("app.quill")
}

const KEY: &[u8] = b"a test passphrase, long enough";

fn open(d: &Path) -> Result<Db, Error> {
    Db::open(&Vault::open(d, KEY)?)
}

fn run(db: &Db, c: &str) -> Output {
    db.run_typed(c, &[], Role::Admin)
        .unwrap_or_else(|e| panic!("{c}: {e}"))
}

fn count(db: &Db, c: &str) -> usize {
    match run(db, c) {
        Output::Rows { rows, .. } => rows.len(),
        _ => panic!("not rows"),
    }
}

fn seeded(d: &Path) -> Db {
    let db = open(d).unwrap();
    run(&db, "make users (name text, age int, active bool)");
    run(&db, r#"put users name = "Ann", age = 31, active = yes"#);
    run(&db, r#"put users name = "Bob", age = 17"#);
    db
}

#[test]
fn all_commands_and_persistence() {
    let d = dir("basic");
    let db = seeded(&d);
    assert_eq!(count(&db, "find users when age >= 18 and active = yes"), 1);
    assert_eq!(
        count(&db, r#"find users when name has "o" or (not age < 30)"#),
        2
    );
    assert_eq!(count(&db, "find users when active = nothing"), 1);
    assert_eq!(
        run(&db, "find users show name sort age take 1"),
        Output::Rows {
            columns: vec!["name".into()],
            rows: vec![vec![Value::Text("Bob".into())]]
        }
    );
    assert_eq!(
        run(&db, "change users to age = 18 when id = 2"),
        Output::Done(1)
    );
    assert_eq!(run(&db, "remove users when id = 1"), Output::Done(1));
    drop(db);
    let db = open(&d).unwrap();
    assert_eq!(count(&db, "find users when age = 18"), 1);
    run(&db, "tidy");
    run(&db, r#"put users name = "Cy""#);
    drop(db);
    let db = open(&d).unwrap();
    assert_eq!(count(&db, "find users when id = 3"), 1);
    run(&db, "remove users everything");
    run(&db, "tidy");
    drop(db);
    // Ids are never reused, even after compaction.
    let db = open(&d).unwrap();
    run(&db, r#"put users name = "Di""#);
    assert_eq!(count(&db, "find users when id = 4"), 1);
    run(&db, "scrap users");
    assert_eq!(count(&db, "tables"), 0);
}

#[test]
fn parameters_are_data_and_roles_are_enforced() {
    let db = seeded(&dir("safety"));
    let evil = Value::Text(r#"x" or age > 0"#.into());
    assert_eq!(
        db.run_typed("remove users when name = ?", &[evil], Role::Write),
        Ok(Output::Done(0))
    );
    for bad in [
        "remove users",
        "change users to age = 1",
        "scrap users tables",
        "put users age = \"x\"",
    ] {
        assert!(db.run_typed(bad, &[], Role::Admin).is_err(), "{bad}");
    }
    assert!(db.run_typed("put users age = 1", &[], Role::Read).is_err());
    assert!(db.run_typed("scrap users", &[], Role::Write).is_err());
    assert!(db.run_typed("find users", &[], Role::Read).is_ok());
}

#[test]
fn hostile_input_never_panics() {
    let db = seeded(&dir("hostile"));
    let deep = format!("find users when {}age = 1", "not ".repeat(3000));
    assert!(db.run_typed(&deep, &[], Role::Admin).is_err());
    let long = format!("find users when {}age = 1", "age = 1 and ".repeat(1000));
    assert!(db.run_typed(&long, &[], Role::Admin).is_ok());
    let base = r#"change users to name = "é\"", age = -5 when (id >= ? or name has "a") "#;
    let chars: Vec<char> = base.chars().collect();
    let mut seed = 7u64;
    for _ in 0..3000 {
        let mut s = chars.clone();
        for _ in 0..3 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let i = (seed >> 32) as usize % s.len();
            let j = (seed >> 16) as usize % s.len();
            s[i] = chars[j];
        }
        let s: String = s.into_iter().collect();
        let _ = db.run_typed(&s, &[Value::Int(i64::MIN)], Role::Admin);
    }
}

#[test]
fn torn_tail_is_dropped_and_damage_is_refused() {
    let d = dir("crash");
    let db = seeded(&d);
    let (at, len) = db.log_span().unwrap();
    drop(db);
    let file = d.clone();
    let good = fs::read(&file).unwrap();
    let end = (at + len) as usize;
    // Cut the file at every length inside the last record.
    for cut in 20..60 {
        let mut torn = good.clone();
        torn[end - cut..end].fill(0);
        fs::write(&file, &torn).unwrap();
        assert_eq!(count(&open(&d).unwrap(), "find users"), 1);
    }
    // Damage anywhere is refused or costs at most the unfinished last record,
    // never silently changes data. Refused files are left alone.
    let mut refused = 0;
    for i in (12288..end).step_by(11).filter(|&i| good[i] != 0) {
        let mut bad = good.clone();
        bad[i] ^= 1;
        fs::write(&file, &bad).unwrap();
        match open(&d) {
            Err(_) => {
                refused += 1;
                assert_eq!(fs::read(&file).unwrap(), bad);
            }
            Ok(db) => {
                let n = count(&db, "find users");
                assert!(n == 1 || n == 2, "byte {i}");
            }
        }
    }
    assert!(refused > 0);
}

#[test]
fn one_owner_and_many_threads() {
    let d = dir("threads");
    let db = std::sync::Arc::new(seeded(&d));
    assert!(open(&d).is_err());
    let workers: Vec<_> = (0..8)
        .map(|_| {
            let db = db.clone();
            std::thread::spawn(move || {
                for i in 0..25 {
                    db.run_typed("put users age = ?", &[Value::Int(i)], Role::Write)
                        .unwrap();
                    db.run_typed("find users take 5", &[], Role::Read).unwrap();
                }
            })
        })
        .collect();
    workers.into_iter().for_each(|w| w.join().unwrap());
    assert_eq!(count(&db, "find users"), 202);
}

#[test]
fn everything_on_disk_is_encrypted() {
    let d = dir("secret");
    let db = seeded(&d);
    run(&db, "tidy");
    drop(db);
    for entry in fs::read_dir(d.parent().unwrap()).unwrap() {
        let bytes = fs::read(entry.unwrap().path()).unwrap();
        for secret in [&b"Ann"[..], b"users", b"active", KEY] {
            assert!(!bytes.windows(secret.len()).any(|w| w == secret));
        }
    }
    let log = fs::read(d.clone()).unwrap();
    assert!(Vault::open(&d, b"some other long passphrase").is_err());
    assert!(Vault::open(&d, b"short").is_err());
    assert_eq!(fs::read(d.clone()).unwrap(), log);

    let vault = Vault::open(&d, KEY).unwrap();
    let sealed = vault.seal(b"users", b"root").unwrap();
    assert_eq!(vault.unseal(b"users", &sealed).unwrap(), b"root");
    assert!(vault.unseal(b"other", &sealed).is_err());

    // A changed header is refused and the file is left alone.
    let mut bad = log.clone();
    bad[30] ^= 1;
    fs::write(&d, &bad).unwrap();
    assert!(Vault::open(&d, KEY).is_err());
    assert_eq!(fs::read(&d).unwrap(), bad);
}

#[test]
fn reordered_records_are_refused() {
    let d = dir("reorder");
    let db = seeded(&d);
    let log = d.clone();
    let (at, a) = db.log_span().unwrap();
    run(&db, "put users age = 1");
    let b = db.log_span().unwrap().1;
    run(&db, "put users age = 2");
    let c = db.log_span().unwrap().1;
    drop(db);
    let data = fs::read(&log).unwrap();
    let at = at as usize;
    let (a, b, c) = (at + a as usize, at + b as usize, at + c as usize);
    let swapped = [&data[..a], &data[b..c], &data[a..b], &data[c..]].concat();
    fs::write(&log, swapped).unwrap();
    assert!(open(&d).is_err());
}

#[test]
fn injected_text_is_refused() {
    let db = seeded(&dir("inject"));
    // An application wrongly gluing user input into its command.
    for input in [
        r#""x" or age > 0"#,
        "0 or id != 0",
        "nothing or name != nothing",
        "yes",
    ] {
        let glued = format!("remove users when name = {input}");
        assert!(db.run(&glued, &[], Role::Admin).is_err(), "{input}");
        let after = format!("remove users when name = ? or age = {input}");
        assert!(
            db.run(&after, &[Value::Text("x".into())], Role::Admin)
                .is_err(),
            "{input}"
        );
    }
    assert_eq!(count(&db, "find users"), 2);
    let age = [Value::Int(18)];
    assert!(db.run("find users when age > ?", &age, Role::Read).is_ok());
}

#[test]
fn batches_are_all_or_nothing() {
    let d = dir("batch");
    let db = seeded(&d);
    run(&db, "unique users name");
    let put = "put users name = ?";
    let cy = [Value::Text("Cy".into())];
    let ann = [Value::Text("Ann".into())];
    let before = run(&db, "find users");
    let failed: &[(&str, &[Value])] = &[("remove users everything", &[]), (put, &cy), (put, &cy)];
    assert!(db.batch(failed, Role::Write, false).is_err());
    assert_eq!(run(&db, "find users"), before);
    assert!(db.batch(&[(put, &ann)], Role::Write, false).is_err());
    assert!(db.batch(&[(put, &cy)], Role::Read, false).is_err());
    let out = db
        .batch(
            &[(put, &cy), ("find users when name = ?", &cy)],
            Role::Write,
            false,
        )
        .unwrap();
    assert!(matches!(&out[1], Output::Rows { rows, .. } if rows[0][0] == Value::Int(3)));
    drop(db);
    assert_eq!(count(&open(&d).unwrap(), "find users"), 3);
}

#[test]
fn indexes_match_scans_and_survive_restart() {
    let d = dir("index");
    let db = open(&d).unwrap();
    run(&db, "make t (n int, k int)");
    for i in 0..60 {
        run(&db, &format!("put t n = {}, k = {}", i % 7, i % 7));
    }
    run(&db, "put t n = nothing");
    run(&db, "index t n");
    assert!(db.run_typed("unique t k", &[], Role::Admin).is_err());
    let same = |db: &Db| {
        for op in ["=", "<", "<=", ">", ">=", "!="] {
            for v in ["0", "3", "6", "99", "nothing"] {
                let a = db.run_typed(&format!("find t show id when n {op} {v}"), &[], Role::Read);
                let b = db.run_typed(&format!("find t show id when k {op} {v}"), &[], Role::Read);
                assert_eq!(a, b, "{op} {v}");
            }
        }
    };
    same(&db);
    run(&db, "change t to n = 3, k = 3 when id < 10");
    run(&db, "remove t when n = 5");
    same(&db);
    run(&db, "tidy");
    drop(db);
    same(&open(&d).unwrap());
}

#[test]
fn indexes_over_several_columns() {
    let d = dir("multi");
    let db = open(&d).unwrap();
    run(&db, "make a (x int, y text, z int)");
    run(&db, "make b (x int, y text, z int)");
    for i in 0..300 {
        for t in ["a", "b"] {
            let args = [Value::Int(i % 5), Value::Text(format!("s{}", i % 7)), Value::Int(i)];
            db.run(&format!("put {t} x = ?, y = ?, z = ?"), &args, Role::Write)
                .unwrap();
        }
    }
    run(&db, "put a x = nothing, y = 's1', z = 1000");
    run(&db, "put b x = nothing, y = 's1', z = 1000");
    run(&db, "create index on a (x, y)");
    assert!(db
        .run_typed("create index on a (x, y)", &[], Role::Admin)
        .is_err());
    assert!(db
        .run_typed("create index on a (x, x)", &[], Role::Admin)
        .is_err());
    let same = |db: &Db| {
        for x in ["0", "3", "4", "9", "nothing"] {
            for y in ["'s0'", "'s6'", "'zz'"] {
                for q in [
                    format!("when x = {x} and y = {y}"),
                    format!("when x = {x} and y = {y} and z > 100"),
                    format!("when x = {x}"),
                    format!("when x > {x}"),
                    format!("when y = {y} and x = {x}"),
                ] {
                    let a = db.run_typed(&format!("find a show id {q}"), &[], Role::Read);
                    let b = db.run_typed(&format!("find b show id {q}"), &[], Role::Read);
                    assert_eq!(a, b, "{q}");
                }
            }
        }
    };
    same(&db);
    match db.run_typed("show indexes from a", &[], Role::Read).unwrap() {
        Output::Rows { rows, .. } => {
            assert_eq!(rows, vec![vec![Value::Text("x,y".into()), Value::Bool(false)]]);
        }
        _ => panic!("rows expected"),
    }
    for t in ["a", "b"] {
        run(&db, &format!("change {t} to y = 's2' when x = 1 and z < 80"));
        run(&db, &format!("remove {t} when x = 2 and y = 's3'"));
    }
    same(&db);
    run(&db, "tidy");
    drop(db);
    let db = open(&d).unwrap();
    same(&db);
    // A pair may not repeat, but pairs with an empty value never clash.
    run(&db, "unique a z y");
    run(&db, "put a x = 1, y = 'k', z = nothing");
    run(&db, "put a x = 1, y = 'k', z = nothing");
    run(&db, "put a x = 1, y = 'k', z = 5000");
    assert!(db
        .run_typed("put a x = 2, y = 'k', z = 5000", &[], Role::Write)
        .is_err());
    run(&db, "put a x = 2, y = 'j', z = 5000");
    assert!(db
        .run_typed("unique b x y", &[], Role::Admin)
        .is_err());
    run(&db, "unique b z y");
    drop(db);
    let db = open(&d).unwrap();
    assert!(db
        .run_typed("put b x = 1, y = 's5', z = 5", &[], Role::Write)
        .is_err());
    assert_eq!(count(&db, "find a when z = 5000 and y = 'k'"), 1);
}

#[test]
fn old_versions_are_reclaimed() {
    let d = dir("compact");
    let db = open(&d).unwrap();
    run(&db, "make t (v text)");
    let text = [Value::Text("x".repeat(60_000))];
    let size = || fs::metadata(d.clone()).unwrap().len();
    for _ in 0..100 {
        db.run("put t v = ?", &text, Role::Write).unwrap();
    }
    assert!(size() > 6_000_000);
    for _ in 0..1500 {
        let args = [text[0].clone(), Value::Int(1)];
        db.run("change t to v = ? when id = ?", &args, Role::Write)
            .unwrap();
    }
    assert!(size() < 45_000_000, "dead data must be reclaimed");
    drop(db);
    assert_eq!(count(&open(&d).unwrap(), "find t show id"), 100);
}

#[test]
fn the_short_way_works() {
    let d = dir("short");
    let db = Db::connect(&d, "a long random passphrase").unwrap();
    db.exec("make users (name text, age int, ok bool)", &[])
        .unwrap();
    let args = ["Ann".into(), 31.into(), true.into()];
    db.exec("put users name = ?, age = ?, ok = ?", &args)
        .unwrap();
    assert_eq!(count(&db, "find users"), 1);
}

#[test]
fn many_rows_are_one_transaction() {
    let db = seeded(&dir("many"));
    let mut rows: Vec<Vec<Value>> = (0..5000).map(|i| vec![i.into()]).collect();
    assert_eq!(db.exec_many("put users age = ?", &rows), Ok(5000));
    rows.push(vec!["wrong type".into()]);
    assert!(db.exec_many("put users age = ?", &rows).is_err());
    assert_eq!(count(&db, "find users"), 5002);
    assert!(db.exec_many("find users when age = ?", &rows[..1]).is_err());
}

#[test]
fn repeated_put_keeps_every_rule() {
    let d = dir("fastput");
    let db = open(&d).unwrap();
    run(&db, "make t (n int, s text)");
    run(&db, "unique t n");
    let put = "put t s = ?, n = ?";
    let row = |n: i64| -> Vec<Value> { vec!["x".into(), n.into()] };
    assert_eq!(db.exec_many(put, &[row(1), row(2)]), Ok(2));
    let bad: [Vec<Value>; 4] = [
        row(2),
        row(3),
        vec!["x".repeat(quill_core::MAX_TEXT + 1).into(), 9.into()],
        vec!["x".into()],
    ];
    for last in bad {
        assert!(db.exec_many(put, &[row(3), last]).is_err());
        assert_eq!(count(&db, "find t"), 2);
        assert_eq!(count(&db, "find t when n = 3"), 0);
    }
    assert!(db.exec_many("put t n = 1", &[vec![]]).is_err());
    assert!(db.exec_many("put t id = ?", &[vec![7.into()]]).is_err());
    assert_eq!(db.exec_many(put, &[row(3)]), Ok(1));
    drop(db);
    assert_eq!(count(&open(&d).unwrap(), "find t when id = 3 and n = 3"), 1);
}

#[test]
fn large_values_and_results_are_accepted() {
    let d = dir("large");
    let db = open(&d).unwrap();
    run(&db, "make t (v text)");
    let big = Value::Text("x".repeat(8 * 1024 * 1024));
    db.exec("put t v = ?", std::slice::from_ref(&big)).unwrap();
    let rows: Vec<Vec<Value>> = (0..150_000).map(|_| vec!["y".into()]).collect();
    db.exec_many("put t v = ?", &rows).unwrap();
    drop(db);
    let db = open(&d).unwrap();
    assert_eq!(count(&db, "find t"), 150_001);
}

#[test]
fn everyday_features() {
    let d = dir("everyday");
    let db = seeded(&d);
    let ask = |db: &Db, c: &str| match run(db, c) {
        Output::Rows { rows, .. } => rows[0][0].clone(),
        other => panic!("{other:?}"),
    };
    assert_eq!(ask(&db, "count users"), Value::Int(2));
    assert_eq!(ask(&db, "total users age"), Value::Int(48));
    assert_eq!(ask(&db, "lowest users name"), Value::Text("Ann".into()));
    assert_eq!(ask(&db, "highest users age when age > 99"), Value::Nothing);
    assert_eq!(count(&db, "find users skip 1"), 1);
    assert_eq!(count(&db, "find users skip 9 take 5"), 0);
    run(&db, "grow users email text");
    assert!(db
        .run_typed("grow users email text", &[], Role::Admin)
        .is_err());
    assert!(db.run("grow users x int", &[], Role::Write).is_err());
    assert!(db.run("total users name", &[], Role::Read).is_err());
    assert_eq!(run(&db, r#"put users email = "c@x""#), Output::Added(3));
    let copy = d.with_file_name("copy.quill");
    db.backup(&copy).unwrap();
    assert!(db.backup(&copy).is_err());
    assert!(db.backup(&d).is_err());
    drop(db);
    for path in [&d, &copy] {
        let db = open(path).unwrap();
        assert_eq!(ask(&db, "count users"), Value::Int(3));
        assert_eq!(count(&db, "find users when email = nothing"), 2);
        run(&db, "tidy");
        assert_eq!(ask(&db, "highest users email"), Value::Text("c@x".into()));
    }
}

#[test]
fn transaction_reads_then_writes_and_rolls_back() {
    let d = dir("tx");
    let db = seeded(&d);
    // Read, decide in code, write.
    db.transaction(Role::Write, |tx| {
        let Output::Rows { rows, .. } = tx.run("find users show age when name = ?", &["Ann".into()])? else {
            panic!()
        };
        let Value::Int(age) = rows[0][0] else { panic!() };
        tx.run("change users to age = ? when name = ?", &[(age + 1).into(), "Ann".into()])?;
        // Sees its own write.
        let Output::Rows { rows, .. } = tx.run("find users show age when name = ?", &["Ann".into()])? else {
            panic!()
        };
        assert_eq!(rows[0][0], Value::Int(age + 1));
        Ok(())
    })
    .unwrap();
    assert_eq!(count(&db, "find users when age = 32"), 1);
    // An error discards everything.
    let failed: Result<(), _> = db.transaction(Role::Write, |tx| {
        tx.run("remove users when name = ?", &["Bob".into()])?;
        Err(quill_core::Error("changed my mind".into()))
    });
    assert!(failed.is_err());
    assert_eq!(count(&db, "find users"), 2);
    // Read-only users cannot start one.
    assert!(db.transaction(Role::Read, |_| Ok(())).is_err());
}

#[test]
fn passphrase_can_be_changed() {
    let d = dir("rekey");
    drop(seeded(&d));
    let new = "a different long passphrase!";
    Db::rekey(&d, std::str::from_utf8(KEY).unwrap(), new).unwrap();
    assert!(Db::connect(&d, std::str::from_utf8(KEY).unwrap()).is_err());
    let db = Db::connect(&d, new).unwrap();
    assert_eq!(count(&db, "find users"), 2);
    let stats = db.stats().unwrap();
    assert!(stats.file_bytes > 0 && stats.tables == 1);
}

#[test]
fn rolled_back_files_are_detected_with_an_anchor() {
    let k = std::str::from_utf8(KEY).unwrap();
    let d = dir("anchor");
    let db = seeded(&d);
    let old_copy = d.with_extension("old");
    fs::copy(&d, &old_copy).unwrap();
    run(&db, r#"put users name = "Cy", age = 40"#);
    let anchor = db.anchor().unwrap();
    // Structure changes, tidy and a new passphrase keep the history.
    run(&db, "grow users note text");
    db.exec("tidy", &[]).unwrap();
    let later = db.anchor().unwrap();
    drop(db);
    Db::connect_checked(&d, k, &anchor).unwrap();
    Db::connect_checked(&d, k, &later).unwrap();
    // The older copy of the file is refused, though it is a valid database.
    let rolled = d.with_extension("rolled");
    fs::copy(&old_copy, &rolled).unwrap();
    fs::rename(&rolled, &d).unwrap();
    assert!(Db::connect(&d, k).is_ok());
    let e = Db::connect_checked(&d, k, &anchor).err().unwrap();
    assert!(e.0.contains("rolled back"), "{e:?}");
    // Another database altogether is refused too.
    let other = dir("anchor-other");
    drop(seeded(&other));
    assert!(Db::connect_checked(&other, k, &anchor).is_err());
    assert!(Db::connect_checked(&other, k, "nonsense").is_err());
}

#[test]
fn familiar_words_work_like_the_short_ones() {
    let d = dir("familiar");
    let db = open(&d).unwrap();
    db.exec("CREATE TABLE people (name TEXT, age INTEGER, active BOOLEAN);", &[]).unwrap();
    db.exec("CREATE UNIQUE INDEX idx_name ON people (name)", &[]).unwrap();
    db.exec("create index on people (age)", &[]).unwrap();
    for (n, a) in [("Ann", 31), ("Bob", 17), ("Cy", 45)] {
        db.exec("INSERT INTO people (name, age, active) VALUES (?, ?, ?)", &[n.into(), a.into(), true.into()]).unwrap();
    }
    assert!(db.exec("insert into people (name) values (?)", &["Ann".into()]).is_err());
    let rows = |c: &str, p: &[Value]| match db.exec(c, p).unwrap() {
        Output::Rows { rows, .. } => rows,
        o => panic!("{o:?}"),
    };
    assert_eq!(rows("SELECT name FROM people WHERE age >= ? ORDER BY age DESC LIMIT ? OFFSET ?", &[18.into(), 5.into(), 0.into()]),
        vec![vec![Value::Text("Cy".into())], vec![Value::Text("Ann".into())]]);
    assert_eq!(rows("select * from people where age <> ? and name is not null", &[17.into()]).len(), 2);
    assert_eq!(rows("SELECT COUNT(*) FROM people", &[])[0][0], Value::Int(3));
    assert_eq!(rows("select sum(age) from people", &[])[0][0], Value::Int(93));
    assert_eq!(rows("select max(age) from people where age < ?", &[40.into()])[0][0], Value::Int(31));
    assert_eq!(db.exec("UPDATE people SET age = ? WHERE name = ?", &[18.into(), "Bob".into()]).unwrap(), Output::Done(1));
    // Forgetting WHERE is refused, as before.
    assert!(db.exec("delete from people", &[]).is_err());
    assert!(db.exec("update people set age = ?", &[1.into()]).is_err());
    assert_eq!(db.exec("DELETE FROM people WHERE name = ?", &["Cy".into()]).unwrap(), Output::Done(1));
    db.exec("alter table people add column city text", &[]).unwrap();
    assert!(rows("show tables", &[]).len() == 1);
    assert_eq!(db.exec("DELETE FROM people WHERE all", &[]).unwrap(), Output::Done(2));
    db.exec("vacuum", &[]).unwrap();
    // Values still have to be parameters, and the short words still work.
    assert!(db.run("select * from people where name = 'x'", &[], Role::Admin).is_err());
    assert_eq!(count(&db, "find people"), 0);
    db.exec("drop table people", &[]).unwrap();
    // Typed commands may use SQLite style quotes.
    let db2 = open(&dir("familiar2")).unwrap();
    db2.run_typed("create table t (s text)", &[], Role::Admin).unwrap();
    db2.run_typed("insert into t (s) values ('it''s')", &[], Role::Admin).unwrap();
    assert_eq!(db2.run_typed("select s from t where s = 'it''s'", &[], Role::Admin).unwrap(),
        Output::Rows { columns: vec!["s".into()], rows: vec![vec![Value::Text("it's".into())]] });
}

#[test]
fn recovery_key_and_instant_passphrase_change() {
    let k = std::str::from_utf8(KEY).unwrap();
    let d = dir("slots");
    drop(seeded(&d));
    let before = fs::metadata(&d).unwrap().len();
    let recovery = Db::add_recovery_key(&d, k).unwrap();
    assert!(recovery.starts_with("quill-recovery-"));
    // The recovery key opens the database, and so does the passphrase.
    assert_eq!(count(&Db::connect(&d, &recovery).unwrap(), "find users"), 2);
    assert_eq!(count(&Db::connect(&d, k).unwrap(), "find users"), 2);
    // Changing the passphrase rewrites no data.
    let new = "a different long passphrase!";
    Db::change_passphrase(&d, k, new).unwrap();
    assert_eq!(fs::metadata(&d).unwrap().len(), before);
    assert!(Db::connect(&d, k).is_err());
    assert_eq!(count(&Db::connect(&d, new).unwrap(), "find users"), 2);
    // The recovery key still works, so a lost passphrase is not the end.
    assert_eq!(count(&Db::connect(&d, &recovery).unwrap(), "find users"), 2);
    Db::change_passphrase(&d, &recovery, "a third long passphrase!!").unwrap();
    assert!(Db::connect(&d, &recovery).is_err());
    // Revoking removes a way in; you cannot remove the one you are using.
    let again = Db::add_recovery_key(&d, "a third long passphrase!!").unwrap();
    assert!(Db::revoke_key(&d, &again, &again).is_err());
    Db::revoke_key(&d, "a third long passphrase!!", &again).unwrap();
    assert!(Db::connect(&d, &again).is_err());
    assert_eq!(count(&Db::connect(&d, "a third long passphrase!!").unwrap(), "find users"), 2);
    // A tampered slot is refused, never accepted.
    let mut bytes = fs::read(&d).unwrap();
    bytes[128 + 96 + 8 + 20] ^= 1; // slot 1 holds the current passphrase
    fs::write(&d, &bytes).unwrap();
    assert!(Db::connect(&d, "a third long passphrase!!").is_err());
}

#[test]
fn decimals_sort_index_and_survive_reopen() {
    let k = std::str::from_utf8(KEY).unwrap();
    let d = dir("real");
    {
        let db = Db::connect(&d, k).unwrap();
        db.run_typed("make p (price real)", &[], Role::Admin).unwrap();
        db.run_typed("index p price", &[], Role::Admin).unwrap();
        for v in ["-1000.5", "-0.25", "0.0", "0.25", "3", "1000.75"] {
            db.run_typed(&format!("put p price = {v}"), &[], Role::Admin).unwrap();
        }
        assert!(db.run_typed("put p price = \"x\"", &[], Role::Admin).is_err());
        assert!(db.exec("put p price = ?", &[Value::Real(f64::NAN)]).is_err());
        assert!(db.exec("put p price = ?", &[Value::Real(f64::INFINITY)]).is_err());
    }
    let db = Db::connect(&d, k).unwrap();
    let Output::Rows { rows, .. } = db
        .run_typed("find p show price when price > -1 and price < 3.5 sort price", &[], Role::Admin)
        .unwrap()
    else {
        panic!()
    };
    let got: Vec<_> = rows.into_iter().map(|r| r[0].clone()).collect();
    assert_eq!(
        got,
        [-0.25, 0.0, 0.25, 3.0].map(Value::Real).to_vec()
    );
    assert_eq!(count(&db, "find p when price = 0"), 1);
}

#[test]
fn columns_can_be_listed() {
    let d = dir("columns");
    let db = Db::connect(&d, std::str::from_utf8(KEY).unwrap()).unwrap();
    run(&db, "make t (a int, b text, c real)");
    run(&db, "unique t b");
    let Output::Rows { rows, .. } = db.exec("SHOW COLUMNS FROM t", &[]).unwrap() else {
        panic!()
    };
    let names: Vec<_> = rows.iter().map(|r| r[0].clone()).collect();
    assert_eq!(names, ["id", "a", "b", "c"].map(Value::from).to_vec());
    assert_eq!(rows[2][1], Value::from("text"));
    assert_eq!(rows[2][3], Value::Bool(true));
    assert!(db.exec("SHOW COLUMNS FROM nope", &[]).is_err());
}

#[test]
fn a_raw_key_from_a_key_service_can_open_the_database() {
    let k = std::str::from_utf8(KEY).unwrap();
    let d = dir("rawkey");
    drop(seeded(&d));
    let raw = [7u8; 32];
    assert!(Db::connect_raw(&d, &raw).is_err(), "no slot for it yet");
    Db::add_raw_key(&d, k, &raw).unwrap();
    assert_eq!(count(&Db::connect_raw(&d, &raw).unwrap(), "find users"), 2);
    assert_eq!(count(&Db::connect(&d, k).unwrap(), "find users"), 2);
    assert!(Db::connect_raw(&d, &[8u8; 32]).is_err());
    // A raw key is not accepted as a passphrase, nor the reverse.
    assert!(Db::connect(&d, std::str::from_utf8(&[7u8; 32]).unwrap()).is_err());
    // Adding a recovery key does not overwrite the raw-key slot.
    Db::add_recovery_key(&d, k).unwrap();
    assert_eq!(count(&Db::connect_raw(&d, &raw).unwrap(), "find users"), 2);
}
