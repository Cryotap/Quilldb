//! C interface to Quill. See `include/quill.h` for the contract.
//! This is the only part of the project that needs `unsafe`.
use quill_core::{Db, Output, Value};
use std::panic::{catch_unwind, AssertUnwindSafe};

pub struct Handle(Db);

#[repr(C)]
pub struct Buffer {
    data: *mut u8,
    len: usize,
}

const ERROR: u8 = 0;
const DONE: u8 = 1;
const ROWS: u8 = 2;

fn give(bytes: Vec<u8>) -> Buffer {
    let mut boxed = bytes.into_boxed_slice();
    let buffer = Buffer {
        data: boxed.as_mut_ptr(),
        len: boxed.len(),
    };
    std::mem::forget(boxed);
    buffer
}

fn text(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&(s.len() as u32).to_le_bytes());
    out.extend_from_slice(s.as_bytes());
}

fn failure(message: &str) -> Vec<u8> {
    let mut out = vec![ERROR];
    text(&mut out, message);
    out
}

fn done(count: u64) -> Vec<u8> {
    let mut out = vec![DONE];
    out.extend_from_slice(&count.to_le_bytes());
    out
}

fn encode(result: Output) -> Vec<u8> {
    match result {
        // `put` reports the new id, other writes the number of rows.
        Output::Done(n) | Output::Added(n) => done(n),
        Output::Rows { columns, rows } => {
            let mut out = vec![ROWS];
            out.extend_from_slice(&(columns.len() as u32).to_le_bytes());
            columns.iter().for_each(|c| text(&mut out, c));
            out.extend_from_slice(&(rows.len() as u32).to_le_bytes());
            for value in rows.iter().flatten() {
                match value {
                    Value::Nothing => out.push(0),
                    Value::Bool(b) => out.extend_from_slice(&[1, u8::from(*b)]),
                    Value::Int(n) => {
                        out.push(2);
                        out.extend_from_slice(&n.to_le_bytes());
                    }
                    Value::Text(s) => {
                        out.push(3);
                        text(&mut out, s);
                    }
                    Value::Real(n) => {
                        out.push(4);
                        out.extend_from_slice(&n.to_bits().to_le_bytes());
                    }
                }
            }
            out
        }
    }
}

fn take<'a>(input: &mut &'a [u8], n: usize) -> Result<&'a [u8], &'static str> {
    if n > input.len() {
        return Err("parameter data is cut short");
    }
    let (head, tail) = input.split_at(n);
    *input = tail;
    Ok(head)
}

fn number(input: &mut &[u8]) -> Result<usize, &'static str> {
    let mut b = [0; 4];
    b.copy_from_slice(take(input, 4)?);
    Ok(u32::from_le_bytes(b) as usize)
}

/// `u32 rows`, then for each row `u32 count` followed by that many values.
fn decode(mut input: &[u8]) -> Result<Vec<Vec<Value>>, &'static str> {
    let input = &mut input;
    let mut rows = Vec::new();
    for _ in 0..number(input)? {
        let mut row = Vec::new();
        for _ in 0..number(input)? {
            row.push(match take(input, 1)?[0] {
                0 => Value::Nothing,
                1 => Value::Bool(take(input, 1)?[0] != 0),
                2 => {
                    let mut b = [0; 8];
                    b.copy_from_slice(take(input, 8)?);
                    Value::Int(i64::from_le_bytes(b))
                }
                3 => {
                    let n = number(input)?;
                    let s = std::str::from_utf8(take(input, n)?);
                    Value::Text(s.map_err(|_| "text is not UTF-8")?.to_string())
                }
                4 => {
                    let mut b = [0; 8];
                    b.copy_from_slice(take(input, 8)?);
                    Value::Real(f64::from_bits(u64::from_le_bytes(b)))
                }
                _ => return Err("unknown parameter type"),
            });
        }
        rows.push(row);
    }
    if input.is_empty() {
        Ok(rows)
    } else {
        Err("extra parameter data")
    }
}

/// # Safety
/// `data` must be null or point to `len` readable bytes.
unsafe fn bytes<'a>(data: *const u8, len: usize) -> &'a [u8] {
    if data.is_null() {
        &[]
    } else {
        std::slice::from_raw_parts(data, len)
    }
}

/// # Safety
/// Pointers must be valid for their lengths; `error` must be writable.
#[no_mangle]
pub unsafe extern "C" fn quill_open(
    path: *const u8,
    path_len: usize,
    key: *const u8,
    key_len: usize,
    error: *mut Buffer,
) -> *mut Handle {
    open(path, path_len, key, key_len, None, error)
}

/// Like `quill_open`, but refuses a file older than `anchor` (a text from
/// `quill_anchor`): one that was rolled back, truncated, or is another database.
///
/// # Safety
/// Pointers must be valid for their lengths; `error` must be writable.
#[no_mangle]
pub unsafe extern "C" fn quill_open_checked(
    path: *const u8,
    path_len: usize,
    key: *const u8,
    key_len: usize,
    anchor: *const u8,
    anchor_len: usize,
    error: *mut Buffer,
) -> *mut Handle {
    let anchor = bytes(anchor, anchor_len);
    open(path, path_len, key, key_len, Some(anchor), error)
}

unsafe fn open(
    path: *const u8,
    path_len: usize,
    key: *const u8,
    key_len: usize,
    anchor: Option<&[u8]>,
    error: *mut Buffer,
) -> *mut Handle {
    let (path, key) = (bytes(path, path_len), bytes(key, key_len));
    let opened = catch_unwind(|| {
        let path = std::str::from_utf8(path).map_err(|_| "path is not UTF-8".to_string())?;
        let key = std::str::from_utf8(key).map_err(|_| "key is not UTF-8".to_string())?;
        match anchor {
            None => Db::connect(path, key),
            Some(a) => {
                let a = std::str::from_utf8(a).map_err(|_| "anchor is not UTF-8".to_string())?;
                Db::connect_checked(path, key, a)
            }
        }
        .map_err(|e| e.0)
    })
    .unwrap_or_else(|_| Err("internal error".into()));
    match opened {
        Ok(db) => Box::into_raw(Box::new(Handle(db))),
        Err(message) => {
            if !error.is_null() {
                error.write(give(failure(&message)));
            }
            std::ptr::null_mut()
        }
    }
}

/// The database's anchor, as a one-row, one-column text result. Store it
/// somewhere the database file cannot reach (and update it as you go).
///
/// # Safety
/// `db` must come from `quill_open` and not be closed.
#[no_mangle]
pub unsafe extern "C" fn quill_anchor(db: *const Handle) -> Buffer {
    let Some(db) = db.as_ref() else {
        return give(failure("database is closed"));
    };
    let result = catch_unwind(AssertUnwindSafe(|| db.0.anchor().map_err(|e| e.0)));
    give(match result {
        Ok(Ok(text)) => encode(quill_core::Output::Rows {
            columns: vec!["anchor".to_string()],
            rows: vec![vec![Value::Text(text)]],
        }),
        Ok(Err(message)) => failure(&message),
        Err(_) => failure("internal error"),
    })
}

/// # Safety
/// `db` must come from `quill_open` and not be closed. `many` = 0 runs one
/// command; otherwise the command repeats for each row as one transaction.
#[no_mangle]
pub unsafe extern "C" fn quill_run(
    db: *const Handle,
    command: *const u8,
    command_len: usize,
    params: *const u8,
    params_len: usize,
    many: i32,
) -> Buffer {
    let Some(db) = db.as_ref() else {
        return give(failure("database is closed"));
    };
    let (command, params) = (bytes(command, command_len), bytes(params, params_len));
    let result = catch_unwind(AssertUnwindSafe(|| {
        let command = std::str::from_utf8(command).map_err(|_| "command is not UTF-8")?;
        let rows = if params.is_empty() {
            Vec::new()
        } else {
            decode(params)?
        };
        Ok::<_, &str>(if many != 0 {
            db.0.exec_many(command, &rows).map(done)
        } else if rows.len() > 1 {
            return Err("several parameter rows need 'many'");
        } else {
            let row = rows.first().map_or(&[][..], |r| r.as_slice());
            db.0.exec(command, row).map(encode)
        })
    }));
    give(match result {
        Ok(Ok(Ok(out))) => out,
        Ok(Ok(Err(e))) => failure(&e.0),
        Ok(Err(message)) => failure(message),
        Err(_) => failure("internal error"),
    })
}

/// # Safety
/// `db` must come from `quill_open` and not be closed.
#[no_mangle]
pub unsafe extern "C" fn quill_backup(db: *const Handle, to: *const u8, to_len: usize) -> Buffer {
    let Some(db) = db.as_ref() else {
        return give(failure("database is closed"));
    };
    let to = bytes(to, to_len);
    let result = catch_unwind(AssertUnwindSafe(|| {
        let to = std::str::from_utf8(to).map_err(|_| "path is not UTF-8".to_string())?;
        db.0.backup(to).map_err(|e| e.0)
    }));
    give(match result {
        Ok(Ok(())) => done(0),
        Ok(Err(message)) => failure(&message),
        Err(_) => failure("internal error"),
    })
}

/// # Safety
/// `buffer` must have been returned by this library and not freed before.
#[no_mangle]
pub unsafe extern "C" fn quill_free(buffer: Buffer) {
    if !buffer.data.is_null() {
        drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(
            buffer.data,
            buffer.len,
        )));
    }
}

/// # Safety
/// `db` must be null or come from `quill_open`, with no call still using it.
#[no_mangle]
pub unsafe extern "C" fn quill_close(db: *mut Handle) {
    if !db.is_null() {
        drop(Box::from_raw(db));
    }
}
