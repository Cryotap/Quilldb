//! Random changes checked against a plain in-memory model, across reopens and
//! with a tiny cache so most reads come from disk.
use quill_core::{Db, Output, Role, Value};
use std::collections::BTreeMap;

const KEY: &str = "a test passphrase, long enough";

fn rows(db: &Db, c: &str, p: &[Value]) -> Vec<Vec<Value>> {
    match db.run(c, p, Role::Admin).unwrap() {
        Output::Rows { rows, .. } => rows,
        o => panic!("{o:?}"),
    }
}

#[test]
fn random_changes_match_a_model() {
    std::env::set_var("QUILL_CACHE_MB", "1");
    let dir = std::env::temp_dir().join(format!("quill-model-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("m.quill");
    let mut db = Db::connect(&path, KEY).unwrap();
    db.exec("make t (k int, s text)", &[]).unwrap();
    db.exec("index t k", &[]).unwrap();
    db.exec("unique t s", &[]).unwrap();
    let mut model: BTreeMap<i64, (i64, String)> = BTreeMap::new();
    let mut next = 1i64;
    let mut seed = 12345u64;
    let mut rnd = move |n: u64| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) % n
    };
    let pad = "x".repeat(300);
    for step in 0..6000 {
        match rnd(10) {
            0..=5 => {
                let k = rnd(50) as i64;
                let s = format!("{step}{pad}");
                let args: Vec<Value> = vec![k.into(), s.clone().into()];
                db.exec("put t k = ?, s = ?", &args).unwrap();
                model.insert(next, (k, s));
                next += 1;
            }
            6 | 7 => {
                let (k, s) = (rnd(50) as i64, format!("c{step}"));
                let n = db
                    .exec("change t to s = ? when k = ? and id < 40", &[s.clone().into(), k.into()])
                    ;
                // Several matches would make `s` repeat, which unique refuses.
                if let Ok(Output::Done(n)) = n {
                    assert!(n <= 1);
                    for (_, v) in model.iter_mut().filter(|(id, v)| v.0 == k && **id < 40) {
                        v.1 = s.clone();
                    }
                }
            }
            8 => {
                let k = rnd(50) as i64;
                let Ok(Output::Done(n)) = db.exec("remove t when k = ?", &[k.into()]) else {
                    panic!()
                };
                let before = model.len();
                model.retain(|_, v| v.0 != k);
                assert_eq!((before - model.len()) as u64, n);
            }
            _ => {
                if rnd(40) == 0 {
                    drop(db);
                    db = Db::connect(&path, KEY).unwrap();
                }
            }
        }
        if step % 500 == 0 {
            let k = rnd(50) as i64;
            let got = rows(&db, "find t show id, s when k = ?", &[k.into()]);
            let want: Vec<_> = model
                .iter()
                .filter(|(_, v)| v.0 == k)
                .map(|(id, v)| vec![Value::Int(*id), Value::Text(v.1.clone())])
                .collect();
            assert_eq!(got, want, "step {step}");
            let n = rows(&db, "count t", &[])[0][0].clone();
            assert_eq!(n, Value::Int(model.len() as i64));
        }
    }
    assert_eq!(rows(&db, "find t show id", &[]).len(), model.len());
    db.exec("tidy", &[]).unwrap();
    assert_eq!(rows(&db, "find t show id", &[]).len(), model.len());
    let _ = std::fs::remove_dir_all(dir);
}
