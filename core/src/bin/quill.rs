//! `quill`: a small command-line shell for a Quill database.
//!
//!     QUILL_KEY='your passphrase' quill app.quill
//!     QUILL_KEY='your passphrase' quill app.quill -c "SELECT * FROM users"
//!
//! Typed input may contain written values ('it''s', 42, 2.5). Never build these
//! lines from untrusted data; use the library with `?` parameters for that.
use quill_core::{Db, Output, Role, Value};
use std::io::{BufRead, Write};

fn show(value: &Value) -> String {
    match value {
        Value::Nothing => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Int(n) => n.to_string(),
        Value::Real(n) => n.to_string(),
        Value::Text(s) => s.replace('\n', "\\n"),
    }
}

fn print(output: Output) {
    match output {
        Output::Done(n) => println!("{n} changed"),
        Output::Added(id) => println!("added, id {id}"),
        Output::Rows { columns, rows } => {
            let cells: Vec<Vec<String>> = rows.iter().map(|r| r.iter().map(show).collect()).collect();
            let widths: Vec<usize> = columns
                .iter()
                .enumerate()
                .map(|(i, c)| cells.iter().map(|r| r[i].chars().count()).chain([c.chars().count()]).max().unwrap_or(0))
                .collect();
            let line = |row: &[String]| {
                row.iter()
                    .zip(&widths)
                    .map(|(c, w)| format!("{c:<w$}"))
                    .collect::<Vec<_>>()
                    .join("  ")
                    .trim_end()
                    .to_string()
            };
            println!("{}", line(&columns));
            println!("{}", widths.iter().map(|w| "-".repeat(*w)).collect::<Vec<_>>().join("  "));
            for row in &cells {
                println!("{}", line(row));
            }
            println!("({} row{})", cells.len(), if cells.len() == 1 { "" } else { "s" });
        }
    }
}

fn run(db: &Db, line: &str) -> bool {
    let line = line.trim();
    if line.is_empty() {
        return true;
    }
    if let Some(dot) = line.strip_prefix('.') {
        let (word, rest) = dot.split_once(' ').unwrap_or((dot, ""));
        match word {
            "quit" | "exit" => return false,
            "tables" => report(db.run_typed("tables", &[], Role::Admin)),
            "anchor" => match db.anchor() {
                Ok(a) => println!("{a}"),
                Err(e) => eprintln!("error: {}", e.0),
            },
            "backup" if !rest.is_empty() => match db.backup(rest.trim()) {
                Ok(()) => println!("backed up to {}", rest.trim()),
                Err(e) => eprintln!("error: {}", e.0),
            },
            "columns" if !rest.is_empty() => {
                report(db.run_typed(&format!("SHOW COLUMNS FROM {}", rest.trim()), &[], Role::Admin))
            }
            _ => println!(".tables  .columns TABLE  .anchor  .backup PATH  .quit"),
        }
        return true;
    }
    report(db.run_typed(line, &[], Role::Admin));
    true
}

fn report(result: Result<Output, quill_core::Error>) {
    match result {
        Ok(output) => print(output),
        Err(e) => eprintln!("error: {}", e.0),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(path) = args.first() else {
        eprintln!("usage: QUILL_KEY=passphrase quill FILE [-c \"command\"]");
        std::process::exit(2);
    };
    let Ok(key) = std::env::var("QUILL_KEY") else {
        eprintln!("set QUILL_KEY to the passphrase (it is not taken on the command line, where others could see it)");
        std::process::exit(2);
    };
    let db = match Db::connect(path, &key) {
        Ok(db) => db,
        Err(e) => {
            eprintln!("error: {}", e.0);
            std::process::exit(1);
        }
    };
    if args.get(1).map(String::as_str) == Some("-c") {
        let Some(command) = args.get(2) else {
            eprintln!("-c needs a command");
            std::process::exit(2);
        };
        run(&db, command);
        return;
    }
    let stdin = std::io::stdin();
    let interactive = std::io::IsTerminal::is_terminal(&stdin);
    loop {
        if interactive {
            print!("quill> ");
            let _ = std::io::stdout().flush();
        }
        let mut line = String::new();
        if stdin.lock().read_line(&mut line).unwrap_or(0) == 0 || !run(&db, &line) {
            break;
        }
    }
}
