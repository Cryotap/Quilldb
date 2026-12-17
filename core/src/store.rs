//! In-memory tables backed by a checksummed, fsynced, append-only log.
//! One command is one log record, so it is applied completely or not at all.
use std::collections::HashMap;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::ops::Bound;
use std::path::Path;
use std::sync::{Arc, RwLock};

use crate::lang::{prepare, Cmp, Command, Expr, Kind, Prepared};
use crate::vault::random16;
use crate::*;

const MAGIC: &[u8; 8] = b"QUILL002";
const PREFIX: usize = 24; // magic, random file id
const START: usize = PREFIX + 40; // prefix, then its authentication
const HEADER: usize = 8; // length, length checksum
const MAX_LIVE_BYTES: usize = 256 * 1024 * 1024;
const TIDY_MIN: u64 = 4 * 1024 * 1024;

#[derive(Debug, PartialEq)]
pub enum Output {
    Done(u64),
    Rows {
        columns: Vec<String>,
        rows: Vec<Vec<Value>>,
    },
}

struct Table {
    columns: Vec<(String, Kind)>,
    rows: BTreeMap<u64, Vec<Value>>,
    next_id: u64,
    indexes: BTreeMap<usize, Index>,
}

struct Index {
    unique: bool,
    // One ordered set of (value, id): no allocation per distinct value.
    set: BTreeSet<(Value, u64)>,
}

impl Index {
    fn add(&mut self, value: &Value, id: u64) {
        self.set.insert((value.clone(), id));
    }

    fn drop_id(&mut self, value: &Value, id: u64) {
        self.set.remove(&(value.clone(), id));
    }

    /// Whether `value` is already held by a row other than `id`.
    fn taken(&self, value: &Value, id: u64) -> bool {
        self.unique
            && *value != Value::Nothing
            && self
                .set
                .range((value.clone(), 0)..=(value.clone(), u64::MAX))
                .any(|(_, other)| *other != id)
    }
}

const MAX_INDEXES: usize = 8;
const MAX_BATCH: usize = 1000;
const CACHED: usize = 256;
const MAX_MANY: usize = 100_000;

enum Op {
    Make(String, Vec<(String, Kind)>),
    Scrap(String),
    Put(String, u64, Vec<Value>),
    Del(String, u64),
    NextId(String, u64),
    Index(String, u32, bool),
}

#[derive(Default)]
struct State {
    tables: BTreeMap<String, Table>,
    live: usize,
}

struct Inner {
    state: State,
    log: File,
    file_id: [u8; 16],
    seq: u64,
    len: u64,
    tidy_at: u64,
    broken: bool,
}

pub struct Db {
    inner: RwLock<Inner>,
    // Commands already read. Holds text with `?`, never parameter values.
    cache: RwLock<HashMap<String, Arc<Prepared>>>,
    vault: Vault,
    _lock: File,
}

pub(crate) fn io(e: std::io::Error) -> Error {
    Error::new(format!("storage error: {}", e.kind()))
}

fn corrupt() -> Error {
    Error::new("database file is corrupt; restore it from a backup")
}

pub(crate) fn private(path: &Path) -> Result<File, Error> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path).map_err(io)
}

pub(crate) fn sync_dir(dir: &Path) -> Result<(), Error> {
    #[cfg(unix)]
    File::open(dir).and_then(|d| d.sync_all()).map_err(io)?;
    let _ = dir;
    Ok(())
}

/// CRC-32 guards the length field. Records themselves are authenticated.
fn crc32(data: &[u8]) -> u32 {
    static TABLE: [u32; 256] = {
        let mut table = [0u32; 256];
        let mut i = 0;
        while i < 256 {
            let mut c = i as u32;
            let mut k = 0;
            while k < 8 {
                c = if c & 1 == 1 {
                    0xEDB8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
                k += 1;
            }
            table[i] = c;
            i += 1;
        }
        table
    };
    !data.iter().fold(!0u32, |c, &b| {
        TABLE[((c ^ b as u32) & 255) as usize] ^ (c >> 8)
    })
}

// ---- encoding ----

fn put_u32(out: &mut Vec<u8>, n: usize) {
    out.extend_from_slice(&(n as u32).to_le_bytes());
}

fn put_str(out: &mut Vec<u8>, s: &str) {
    put_u32(out, s.len());
    out.extend_from_slice(s.as_bytes());
}

fn encode(ops: &[Op]) -> Vec<u8> {
    let mut body = Vec::new();
    for op in ops {
        encode_into(&mut body, op);
    }
    body
}

fn encode_into(body: &mut Vec<u8>, op: &Op) {
    match op {
        Op::Make(t, cols) => {
            body.push(1);
            put_str(body, t);
            put_u32(body, cols.len());
            for (name, kind) in cols {
                put_str(body, name);
                body.push(*kind as u8);
            }
        }
        Op::Scrap(t) => {
            body.push(2);
            put_str(body, t);
        }
        Op::Put(t, id, values) => encode_put(body, t, *id, values),
        Op::Index(t, column, unique) => {
            body.push(6);
            put_str(body, t);
            body.extend_from_slice(&column.to_le_bytes());
            body.push(u8::from(*unique));
        }
        Op::Del(t, id) | Op::NextId(t, id) => {
            body.push(if matches!(op, Op::Del(..)) { 4 } else { 5 });
            put_str(body, t);
            body.extend_from_slice(&id.to_le_bytes());
        }
    }
}

fn encode_put(body: &mut Vec<u8>, t: &str, id: u64, values: &[Value]) {
    body.push(3);
    put_str(body, t);
    body.extend_from_slice(&id.to_le_bytes());
    put_u32(body, values.len());
    for v in values {
        match v {
            Value::Nothing => body.push(0),
            Value::Bool(b) => body.extend_from_slice(&[1, u8::from(*b)]),
            Value::Int(n) => {
                body.push(2);
                body.extend_from_slice(&n.to_le_bytes());
            }
            Value::Text(s) => {
                body.push(3);
                put_str(body, s);
            }
        }
    }
}

/// Ties a record to its file and position, so it cannot be moved or replayed.
fn context(file_id: &[u8; 16], seq: u64) -> Vec<u8> {
    [MAGIC.as_slice(), file_id, &seq.to_le_bytes()].concat()
}

fn frame(vault: &Vault, file_id: &[u8; 16], seq: u64, ops: &[Op]) -> Result<Vec<u8>, Error> {
    seal_frame(vault, file_id, seq, &encode(ops))
}

fn seal_frame(vault: &Vault, file_id: &[u8; 16], seq: u64, body: &[u8]) -> Result<Vec<u8>, Error> {
    let sealed = vault.seal(&context(file_id, seq), body)?;
    let len = (sealed.len() as u32).to_le_bytes();
    Ok([len.as_slice(), &crc32(&len).to_le_bytes(), &sealed].concat())
}

fn log_header(vault: &Vault, file_id: &[u8; 16]) -> Result<Vec<u8>, Error> {
    let mut out = [MAGIC.as_slice(), file_id].concat();
    let check = vault.seal(&out, b"")?;
    out.extend(check);
    Ok(out)
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], Error> {
        if n > self.0.len() {
            return Err(corrupt());
        }
        let (head, tail) = self.0.split_at(n);
        self.0 = tail;
        Ok(head)
    }
    fn u8(&mut self) -> Result<u8, Error> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> Result<usize, Error> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().map_err(|_| corrupt())?) as usize)
    }
    fn u64(&mut self) -> Result<u64, Error> {
        Ok(u64::from_le_bytes(
            self.take(8)?.try_into().map_err(|_| corrupt())?,
        ))
    }
    fn str(&mut self) -> Result<String, Error> {
        let n = self.u32()?;
        String::from_utf8(self.take(n)?.to_vec()).map_err(|_| corrupt())
    }
    fn op(&mut self) -> Result<Op, Error> {
        let tag = self.u8()?;
        let table = self.str()?;
        Ok(match tag {
            1 => {
                let mut cols = Vec::new();
                for _ in 0..self.u32()? {
                    let name = self.str()?;
                    let kind = match self.u8()? {
                        0 => Kind::Int,
                        1 => Kind::Text,
                        2 => Kind::Bool,
                        _ => return Err(corrupt()),
                    };
                    cols.push((name, kind));
                }
                Op::Make(table, cols)
            }
            2 => Op::Scrap(table),
            3 => {
                let id = self.u64()?;
                let mut values = Vec::new();
                for _ in 0..self.u32()? {
                    values.push(match self.u8()? {
                        0 => Value::Nothing,
                        1 => Value::Bool(self.u8()? != 0),
                        2 => Value::Int(self.u64()? as i64),
                        3 => Value::Text(self.str()?),
                        _ => return Err(corrupt()),
                    });
                }
                Op::Put(table, id, values)
            }
            4 => Op::Del(table, self.u64()?),
            5 => Op::NextId(table, self.u64()?),
            6 => {
                let column = self.u32()? as u32;
                Op::Index(table, column, self.u8()? != 0)
            }
            _ => return Err(corrupt()),
        })
    }
}

// ---- state ----

fn size(values: &[Value]) -> usize {
    64 + values
        .iter()
        .map(|v| 32 + if let Value::Text(s) = v { s.len() } else { 0 })
        .sum::<usize>()
}

impl State {
    fn apply(&mut self, op: Op) -> Result<(), Error> {
        match op {
            Op::Make(name, columns) => {
                let table = Table {
                    columns,
                    rows: BTreeMap::new(),
                    next_id: 1,
                    indexes: BTreeMap::new(),
                };
                if self.tables.insert(name, table).is_some() {
                    return Err(corrupt());
                }
            }
            Op::Scrap(name) => {
                let table = self.tables.remove(&name).ok_or_else(corrupt)?;
                self.live -= table.rows.values().map(|r| size(r)).sum::<usize>();
            }
            Op::Put(name, id, values) => {
                let table = self.tables.get_mut(&name).ok_or_else(corrupt)?;
                if values.len() != table.columns.len() {
                    return Err(corrupt());
                }
                table.next_id = table.next_id.max(id.checked_add(1).ok_or_else(corrupt)?);
                self.live += size(&values);
                let old = table.rows.get(&id);
                for (&i, index) in &mut table.indexes {
                    if let Some(old) = old {
                        index.drop_id(&old[i], id);
                    }
                    index.add(&values[i], id);
                }
                if let Some(old) = table.rows.insert(id, values) {
                    self.live -= size(&old);
                }
            }
            Op::Del(name, id) => {
                let table = self.tables.get_mut(&name).ok_or_else(corrupt)?;
                let old = table.rows.remove(&id).ok_or_else(corrupt)?;
                for (&i, index) in &mut table.indexes {
                    index.drop_id(&old[i], id);
                }
                self.live -= size(&old);
            }
            Op::Index(name, column, unique) => {
                let table = self.tables.get_mut(&name).ok_or_else(corrupt)?;
                let i = column as usize;
                if i >= table.columns.len() {
                    return Err(corrupt());
                }
                let mut index = Index {
                    unique,
                    set: BTreeSet::new(),
                };
                for (&id, row) in &table.rows {
                    index.add(&row[i], id);
                }
                table.indexes.insert(i, index);
            }
            Op::NextId(name, id) => {
                let table = self.tables.get_mut(&name).ok_or_else(corrupt)?;
                table.next_id = table.next_id.max(id);
            }
        }
        Ok(())
    }

    fn table(&self, name: &str) -> Result<&Table, Error> {
        self.tables
            .get(name)
            .ok_or_else(|| Error::new("no such table"))
    }
}

// ---- queries ----

/// `None` means the built-in `id` column.
fn column(table: &Table, name: &str) -> Result<Option<usize>, Error> {
    if name == "id" {
        return Ok(None);
    }
    table
        .columns
        .iter()
        .position(|(n, _)| n == name)
        .map(Some)
        .ok_or_else(|| Error::new("no such column"))
}

fn fits(kind: Kind, value: &Value) -> bool {
    matches!(
        (kind, value),
        (_, Value::Nothing)
            | (Kind::Int, Value::Int(_))
            | (Kind::Text, Value::Text(_))
            | (Kind::Bool, Value::Bool(_))
    )
}

/// Reject bad columns and types up front, even when the table is empty.
fn check(table: &Table, expr: &Expr) -> Result<(), Error> {
    match expr {
        Expr::Not(e) => check(table, e),
        Expr::All(es) | Expr::Any(es) => es.iter().try_for_each(|e| check(table, e)),
        Expr::Cmp(name, op, value) => {
            let kind = column(table, name)?.map_or(Kind::Int, |i| table.columns[i].1);
            if !fits(kind, value) {
                return Err(Error::new("wrong type in condition"));
            }
            if matches!(op, Cmp::Has) && (kind != Kind::Text || *value == Value::Nothing) {
                return Err(Error::new("'has' works on text only"));
            }
            Ok(())
        }
    }
}

fn matches_row(table: &Table, id: u64, row: &[Value], expr: &Expr) -> bool {
    match expr {
        Expr::Not(e) => !matches_row(table, id, row, e),
        Expr::All(es) => es.iter().all(|e| matches_row(table, id, row, e)),
        Expr::Any(es) => es.iter().any(|e| matches_row(table, id, row, e)),
        Expr::Cmp(name, op, want) => {
            let held;
            let have = match column(table, name) {
                Ok(Some(i)) => &row[i],
                Ok(None) => {
                    held = Value::Int(id as i64);
                    &held
                }
                Err(_) => return false,
            };
            let real = *have != Value::Nothing && *want != Value::Nothing;
            match op {
                Cmp::Eq => have == want,
                Cmp::Ne => have != want,
                Cmp::Lt => real && have < want,
                Cmp::Le => real && have <= want,
                Cmp::Gt => real && have > want,
                Cmp::Ge => real && have >= want,
                Cmp::Has => {
                    matches!((have, want), (Value::Text(a), Value::Text(b)) if a.contains(b.as_str()))
                }
            }
        }
    }
}

/// Ids worth checking according to an index, or `None` to scan the table.
fn candidates(table: &Table, expr: &Expr) -> Option<Vec<u64>> {
    match expr {
        Expr::All(items) => items.iter().find_map(|e| candidates(table, e)),
        Expr::Cmp(name, op, want) => {
            let Ok(at) = column(table, name) else {
                return None;
            };
            let Some(i) = at else {
                return match (op, want) {
                    (Cmp::Eq, Value::Int(n)) => Some(vec![*n as u64]),
                    _ => None,
                };
            };
            let index = table.indexes.get(&i)?;
            if *want == Value::Nothing {
                return None;
            }
            let first = || (want.clone(), 0);
            let last = || (want.clone(), u64::MAX);
            let above_nothing = Bound::Excluded((Value::Nothing, u64::MAX));
            let bounds = match op {
                Cmp::Eq => (Bound::Included(first()), Bound::Included(last())),
                Cmp::Gt => (Bound::Excluded(last()), Bound::Unbounded),
                Cmp::Ge => (Bound::Included(first()), Bound::Unbounded),
                Cmp::Lt => (above_nothing, Bound::Excluded(first())),
                Cmp::Le => (above_nothing, Bound::Included(last())),
                Cmp::Ne | Cmp::Has => return None,
            };
            let mut ids: Vec<u64> = index.set.range(bounds).map(|(_, id)| *id).collect();
            ids.sort_unstable();
            Some(ids)
        }
        _ => None,
    }
}

/// Matching rows in id order.
fn select<'a>(table: &'a Table, when: Option<&Expr>) -> Result<Vec<(u64, &'a Vec<Value>)>, Error> {
    if let Some(e) = when {
        check(table, e)?;
    }
    let keep = |id: u64, row: &[Value]| when.is_none_or(|e| matches_row(table, id, row, e));
    Ok(match when.and_then(|e| candidates(table, e)) {
        Some(ids) => ids
            .into_iter()
            .filter_map(|id| table.rows.get(&id).map(|row| (id, row)))
            .filter(|(id, row)| keep(*id, row))
            .collect(),
        None => table
            .rows
            .iter()
            .filter(|(id, row)| keep(**id, row))
            .map(|(id, row)| (*id, row))
            .collect(),
    })
}

fn duplicate() -> Error {
    Error::new("value must be unique")
}

fn query(state: &State, command: &Command) -> Result<Output, Error> {
    match command {
        Command::Tables => Ok(Output::Rows {
            columns: vec!["table".into()],
            rows: state
                .tables
                .keys()
                .map(|k| vec![Value::Text(k.clone())])
                .collect(),
        }),
        Command::Find {
            table,
            show,
            when,
            sort,
            take,
        } => {
            let table = state.table(table)?;
            let columns: Vec<String> = if show.is_empty() {
                std::iter::once("id".to_string())
                    .chain(table.columns.iter().map(|c| c.0.clone()))
                    .collect()
            } else {
                show.clone()
            };
            let places = columns
                .iter()
                .map(|name| column(table, name))
                .collect::<Result<Vec<_>, _>>()?;
            let mut found = select(table, when.as_ref())?;
            if let Some((name, down)) = sort {
                let at = column(table, name)?;
                found.sort_by(|a, b| {
                    let order = match at {
                        None => a.0.cmp(&b.0),
                        Some(i) => a.1[i].cmp(&b.1[i]),
                    };
                    if *down {
                        order.reverse()
                    } else {
                        order
                    }
                });
            }
            found.truncate(take.unwrap_or(usize::MAX));
            if found.len() > MAX_RESULT_ROWS {
                return Err(Error::new("too many rows; add 'take'"));
            }
            let mut rows = Vec::with_capacity(found.len());
            let mut bytes = 0;
            for (id, row) in found {
                let out: Vec<Value> = places
                    .iter()
                    .map(|at| at.map_or(Value::Int(id as i64), |i| row[i].clone()))
                    .collect();
                bytes += size(&out);
                if bytes > MAX_RESULT_BYTES {
                    return Err(Error::new("result too large; add 'take' or 'show'"));
                }
                rows.push(out);
            }
            Ok(Output::Rows { columns, rows })
        }
        _ => Err(Error::new("not a query")),
    }
}

fn assign(table: &Table, row: &mut [Value], pairs: &[(String, Value)]) -> Result<(), Error> {
    for (name, value) in pairs {
        let i = column(table, name)?.ok_or_else(|| Error::new("id cannot be set"))?;
        if !fits(table.columns[i].1, value) {
            return Err(Error::new("wrong type for column"));
        }
        row[i] = value.clone();
    }
    Ok(())
}

/// Turn a write command into log operations without changing anything.
fn plan(state: &State, command: Command) -> Result<(Vec<Op>, u64), Error> {
    match command {
        Command::Make(name, columns) => {
            if state.tables.contains_key(&name) {
                return Err(Error::new("table already exists"));
            }
            if state.tables.len() >= MAX_TABLES || columns.len() > MAX_COLUMNS {
                return Err(Error::new("too many tables or columns"));
            }
            for (i, (column, _)) in columns.iter().enumerate() {
                if column == "id" || columns[..i].iter().any(|c| c.0 == *column) {
                    return Err(Error::new("duplicate or reserved column name"));
                }
            }
            Ok((vec![Op::Make(name, columns)], 0))
        }
        Command::Scrap(name) => {
            state.table(&name)?;
            Ok((vec![Op::Scrap(name)], 0))
        }
        Command::Index(name, column_name, unique) => {
            let table = state.table(&name)?;
            let i =
                column(table, &column_name)?.ok_or_else(|| Error::new("id is already indexed"))?;
            if table.indexes.contains_key(&i) {
                return Err(Error::new("column is already indexed"));
            }
            if table.indexes.len() >= MAX_INDEXES {
                return Err(Error::new("too many indexes"));
            }
            if unique {
                let mut seen = BTreeSet::new();
                let repeated = table
                    .rows
                    .values()
                    .any(|r| r[i] != Value::Nothing && !seen.insert(&r[i]));
                if repeated {
                    return Err(duplicate());
                }
            }
            Ok((vec![Op::Index(name, i as u32, unique)], 0))
        }
        Command::Put(name, pairs) => {
            let table = state.table(&name)?;
            let mut row = vec![Value::Nothing; table.columns.len()];
            assign(table, &mut row, &pairs)?;
            if state.live + size(&row) > MAX_LIVE_BYTES {
                return Err(Error::new("database is full"));
            }
            if table
                .indexes
                .iter()
                .any(|(&i, x)| x.taken(&row[i], table.next_id))
            {
                return Err(duplicate());
            }
            Ok((vec![Op::Put(name, table.next_id, row)], 1))
        }
        Command::Change(name, pairs, when) => {
            let table = state.table(&name)?;
            assign(
                table,
                &mut vec![Value::Nothing; table.columns.len()],
                &pairs,
            )?;
            let mut ops = Vec::new();
            let mut live = state.live;
            let found = select(table, when.as_ref())?;
            let many = found.len() > 1;
            for (id, old) in found {
                let mut row = old.clone();
                assign(table, &mut row, &pairs)?;
                live = live - size(old) + size(&row);
                if live > MAX_LIVE_BYTES {
                    return Err(Error::new("database is full"));
                }
                let clash = table.indexes.iter().any(|(&i, x)| {
                    let assigned = pairs.iter().any(|(n, _)| *n == table.columns[i].0);
                    x.taken(&row[i], id)
                        || (many && assigned && x.unique && row[i] != Value::Nothing)
                });
                if clash {
                    return Err(duplicate());
                }
                ops.push(Op::Put(name.clone(), id, row));
            }
            let n = ops.len() as u64;
            Ok((ops, n))
        }
        Command::Remove(name, when) => {
            let table = state.table(&name)?;
            let ops: Vec<Op> = select(table, when.as_ref())?
                .into_iter()
                .map(|(id, _)| Op::Del(name.clone(), id))
                .collect();
            let n = ops.len() as u64;
            Ok((ops, n))
        }
        _ => Err(Error::new("not a write")),
    }
}

impl Inner {
    /// Applies each command in memory, then writes them all as one record.
    /// `undo` collects what is needed to take the changes back on failure.
    fn transaction(
        &mut self,
        vault: &Vault,
        commands: Vec<Command>,
        body: &mut Vec<u8>,
        undo: &mut Vec<(Op, u64)>,
    ) -> Result<Vec<Output>, Error> {
        let mut outputs = Vec::new();
        let mut result_bytes = 0;
        for command in commands {
            if matches!(command, Command::Tables | Command::Find { .. }) {
                let output = query(&self.state, &command)?;
                if let Output::Rows { rows, .. } = &output {
                    result_bytes += rows.iter().map(|r| size(r)).sum::<usize>();
                    if result_bytes > MAX_RESULT_BYTES {
                        return Err(Error::new("result too large; add 'take' or 'show'"));
                    }
                }
                outputs.push(output);
                continue;
            }
            let (ops, count) = plan(&self.state, command)?;
            for op in ops {
                let (name, id) = match &op {
                    Op::Put(name, id, _) | Op::Del(name, id) => (name.clone(), *id),
                    _ => return Err(Error::new("that command cannot be used in a batch")),
                };
                let table = self.state.table(&name)?;
                let back = match table.rows.get(&id) {
                    Some(row) => Op::Put(name, id, row.clone()),
                    None => Op::Del(name, id),
                };
                undo.push((back, table.next_id));
                encode_into(body, &op);
                self.state.apply(op)?;
            }
            outputs.push(Output::Done(count));
        }
        if !body.is_empty() {
            let bytes = seal_frame(vault, &self.file_id, self.seq, body)?;
            if bytes.len() > MAX_LIVE_BYTES {
                return Err(Error::new("change is too large; use smaller batches"));
            }
            self.commit(&bytes)?;
        }
        Ok(outputs)
    }

    fn commit(&mut self, frame: &[u8]) -> Result<(), Error> {
        let written = self
            .log
            .seek(SeekFrom::Start(self.len))
            .and_then(|_| self.log.write_all(frame))
            .and_then(|_| self.log.sync_data());
        if let Err(e) = written {
            // After a failed sync the disk state is unknown: stop writing.
            self.broken = true;
            let _ = self.log.set_len(self.len);
            return Err(io(e));
        }
        self.len += frame.len() as u64;
        self.seq += 1;
        Ok(())
    }

    /// Add one row per set of parameters, then save them as a single record.
    fn append_rows(
        &mut self,
        vault: &Vault,
        name: &str,
        places: &[usize],
        rows: &[Vec<Value>],
    ) -> Result<u64, Error> {
        let mut body = Vec::new();
        let State { tables, live } = &mut self.state;
        let table = tables
            .get_mut(name)
            .ok_or_else(|| Error::new("no such table"))?;
        for params in rows {
            if params.len() != places.len() {
                return Err(Error::new("wrong number of parameters"));
            }
            let mut row = vec![Value::Nothing; table.columns.len()];
            for (&i, value) in places.iter().zip(params) {
                if !fits(table.columns[i].1, value) {
                    return Err(Error::new("wrong type for column"));
                }
                if matches!(value, Value::Text(s) if s.len() > MAX_TEXT) {
                    return Err(Error::new("text is too long"));
                }
                row[i] = value.clone();
            }
            let id = table.next_id;
            if table.indexes.iter().any(|(&i, x)| x.taken(&row[i], id)) {
                return Err(duplicate());
            }
            let bytes = size(&row);
            if *live + bytes > MAX_LIVE_BYTES {
                return Err(Error::new("database is full"));
            }
            encode_put(&mut body, name, id, &row);
            for (&i, index) in &mut table.indexes {
                index.add(&row[i], id);
            }
            table.rows.insert(id, row);
            table.next_id = id + 1;
            *live += bytes;
        }
        if !body.is_empty() {
            let bytes = seal_frame(vault, &self.file_id, self.seq, &body)?;
            if bytes.len() > MAX_LIVE_BYTES {
                return Err(Error::new("change is too large; use smaller batches"));
            }
            self.commit(&bytes)?;
        }
        Ok(rows.len() as u64)
    }

    /// Whether the log is large and mostly superseded data. `live` overstates the
    /// encoded size of the rows, so a log that only grew is never rewritten.
    fn wasteful(&self) -> bool {
        self.len > self.tidy_at && self.len > 2 * self.state.live as u64
    }

    /// Rewrite the log with live data only, then atomically swap it in.
    fn tidy(&mut self, vault: &Vault) -> Result<(), Error> {
        let dir = vault.dir();
        let temp = dir.join("quill.log.new");
        let mut file = private(&temp)?;
        file.set_len(0).map_err(io)?;
        let file_id = random16();
        let head = log_header(vault, &file_id)?;
        file.write_all(&head).map_err(io)?;
        let (mut len, mut seq) = (head.len() as u64, 0);
        let mut add = |ops: &[Op]| -> Result<(), Error> {
            let bytes = frame(vault, &file_id, seq, ops)?;
            file.write_all(&bytes).map_err(io)?;
            len += bytes.len() as u64;
            seq += 1;
            Ok(())
        };
        for (name, t) in &self.state.tables {
            add(&[
                Op::Make(name.clone(), t.columns.clone()),
                Op::NextId(name.clone(), t.next_id),
            ])?;
            let mut chunk = Vec::new();
            for (id, row) in &t.rows {
                chunk.push(Op::Put(name.clone(), *id, row.clone()));
                if chunk.len() == 256 {
                    add(&chunk)?;
                    chunk.clear();
                }
            }
            if !chunk.is_empty() {
                add(&chunk)?;
            }
            for (&i, index) in &t.indexes {
                add(&[Op::Index(name.clone(), i as u32, index.unique)])?;
            }
        }
        file.sync_all().map_err(io)?;
        fs::rename(&temp, dir.join("quill.log")).map_err(io)?;
        self.log = file;
        self.file_id = file_id;
        self.seq = seq;
        self.len = len;
        self.tidy_at = TIDY_MIN.max(len * 2);
        if let Err(e) = sync_dir(dir) {
            self.broken = true;
            return Err(e);
        }
        Ok(())
    }
}

/// Replay the log. An unfinished final record is dropped; damage elsewhere is fatal.
/// Returns the state, the file id, the record count and the length kept.
fn replay(vault: &Vault, data: &[u8]) -> Result<(State, [u8; 16], u64, usize), Error> {
    if data.len() < START || !data.starts_with(MAGIC) {
        return Err(corrupt());
    }
    vault
        .unseal(&data[..PREFIX], &data[PREFIX..START])
        .map_err(|_| corrupt())?;
    let file_id: [u8; 16] = data[MAGIC.len()..PREFIX]
        .try_into()
        .map_err(|_| corrupt())?;
    let mut state = State::default();
    let (mut at, mut seq) = (START, 0);
    while at < data.len() {
        let rest = &data[at..];
        if rest.len() < HEADER || rest.iter().all(|&b| b == 0) {
            break;
        }
        let word = |i: usize| u32::from_le_bytes([rest[i], rest[i + 1], rest[i + 2], rest[i + 3]]);
        if crc32(&rest[..4]) != word(4) {
            return Err(corrupt());
        }
        let end = HEADER + word(0) as usize;
        if end > rest.len() {
            break;
        }
        let body = match vault.unseal(&context(&file_id, seq), &rest[HEADER..end]) {
            Ok(body) => body,
            Err(_) if end == rest.len() => break,
            Err(_) => return Err(corrupt()),
        };
        let mut reader = Reader(&body);
        while !reader.0.is_empty() {
            state.apply(reader.op()?)?;
        }
        at += end;
        seq += 1;
    }
    Ok((state, file_id, seq, at))
}

impl Db {
    /// Opens the database in `dir`, creating it if needed.
    ///
    /// ```no_run
    /// # fn main() -> Result<(), quill_core::Error> {
    /// let db = quill_core::Db::connect("data", "a long random passphrase")?;
    /// db.exec("make users (name text)", &[])?;
    /// db.exec("put users name = ?", &["Ann".into()])?;
    /// println!("{:?}", db.exec("find users", &[])?);
    /// # Ok(())
    /// # }
    /// ```
    pub fn connect(dir: impl AsRef<Path>, passphrase: &str) -> Result<Db, Error> {
        Db::open(&Vault::open(dir, passphrase.as_bytes())?)
    }

    /// Runs one command with full rights. Values go in `params`, one per `?`.
    pub fn exec(&self, command: &str, params: &[Value]) -> Result<Output, Error> {
        self.run(command, params, Role::Admin)
    }

    pub fn open(vault: &Vault) -> Result<Db, Error> {
        let vault = vault.clone();
        let dir = vault.dir();
        let lock = private(&dir.join("quill.lock"))?;
        lock.try_lock()
            .map_err(|_| Error::new("database is already open elsewhere"))?;

        let path = dir.join("quill.log");
        if !path.exists() {
            // Written aside and renamed, so a log is never seen half created.
            let temp = dir.join("quill.log.new");
            let mut file = private(&temp)?;
            file.set_len(0).map_err(io)?;
            file.write_all(&log_header(&vault, &random16())?)
                .map_err(io)?;
            file.sync_all().map_err(io)?;
            fs::rename(&temp, &path).map_err(io)?;
            sync_dir(dir)?;
        }
        let mut log = private(&path)?;
        let mut data = Vec::new();
        log.read_to_end(&mut data).map_err(io)?;
        let (state, file_id, seq, len) = replay(&vault, &data)?;
        if len < data.len() {
            // Keep what is cut off (still encrypted) in case it is needed.
            let mut dropped = private(&dir.join("quill.log.dropped"))?;
            dropped.set_len(0).map_err(io)?;
            dropped.write_all(&data[len..]).map_err(io)?;
            dropped.sync_all().map_err(io)?;
            log.set_len(len as u64).map_err(io)?;
            log.sync_all().map_err(io)?;
        }
        let len = len as u64;
        let inner = Inner {
            state,
            log,
            file_id,
            seq,
            len,
            tidy_at: TIDY_MIN.max(len * 2),
            broken: false,
        };
        Ok(Db {
            cache: RwLock::default(),
            inner: RwLock::new(inner),
            vault,
            _lock: lock,
        })
    }

    /// Run one command as `role`, binding `params` to each `?` in order.
    /// Values written inside the command are refused, which blocks injection.
    pub fn run(&self, source: &str, params: &[Value], role: Role) -> Result<Output, Error> {
        self.execute(self.prepared(source)?.bind(params, false)?, role)
    }

    /// Like `run`, but allows written values. Only for commands a person types;
    /// never build `source` from untrusted input.
    pub fn run_typed(&self, source: &str, params: &[Value], role: Role) -> Result<Output, Error> {
        self.execute(prepare(source)?.bind(params, true)?, role)
    }

    fn prepared(&self, source: &str) -> Result<Arc<Prepared>, Error> {
        if let Some(found) = self.cache.read().ok().and_then(|c| c.get(source).cloned()) {
            return Ok(found);
        }
        let made = Arc::new(prepare(source)?);
        // Bounded, and only short commands, so it cannot be used to fill memory.
        if source.len() <= 512 {
            if let Ok(mut cache) = self.cache.write() {
                if cache.len() >= CACHED {
                    cache.clear();
                }
                cache.insert(source.to_string(), made.clone());
            }
        }
        Ok(made)
    }

    fn execute(&self, command: Command, role: Role) -> Result<Output, Error> {
        let needed = match command {
            Command::Tables | Command::Find { .. } => Role::Read,
            Command::Put(..) | Command::Change(..) | Command::Remove(..) => Role::Write,
            Command::Make(..) | Command::Scrap(..) | Command::Index(..) | Command::Tidy => {
                Role::Admin
            }
        };
        if role < needed {
            return Err(Error::new("permission denied"));
        }
        let unavailable = || Error::new("database unavailable; restart the server");
        if needed == Role::Read {
            let inner = self.inner.read().map_err(|_| unavailable())?;
            return query(&inner.state, &command);
        }
        let mut inner = self.inner.write().map_err(|_| unavailable())?;
        if inner.broken {
            return Err(unavailable());
        }
        if matches!(command, Command::Tidy) {
            inner.tidy(&self.vault)?;
            return Ok(Output::Done(0));
        }
        let (ops, count) = plan(&inner.state, command)?;
        if !ops.is_empty() {
            let frame = frame(&self.vault, &inner.file_id, inner.seq, &ops)?;
            if frame.len() > MAX_LIVE_BYTES {
                return Err(Error::new("change is too large; narrow the condition"));
            }
            inner.commit(&frame)?;
            for op in ops {
                inner.state.apply(op)?;
            }
            if inner.wasteful() && inner.tidy(&self.vault).is_err() {
                // The write is already durable; try compacting again later.
                inner.tidy_at = inner.len * 2;
            }
        }
        Ok(Output::Done(count))
    }

    /// Run several commands as one transaction: every change is saved, or none.
    /// Later commands see earlier ones. Only data commands are allowed.
    pub fn batch(
        &self,
        commands: &[(&str, &[Value])],
        role: Role,
        typed: bool,
    ) -> Result<Vec<Output>, Error> {
        if commands.len() > MAX_BATCH {
            return Err(Error::new("too many commands in one batch"));
        }
        let mut parsed = Vec::with_capacity(commands.len());
        for (source, params) in commands {
            let command = if typed {
                prepare(source)?.bind(params, true)?
            } else {
                self.prepared(source)?.bind(params, false)?
            };
            let needed = match command {
                Command::Tables | Command::Find { .. } => Role::Read,
                Command::Put(..) | Command::Change(..) | Command::Remove(..) => Role::Write,
                _ => return Err(Error::new("that command cannot be used in a batch")),
            };
            if role < needed {
                return Err(Error::new("permission denied"));
            }
            parsed.push(command);
        }
        self.all_or_nothing(parsed)
    }

    /// Run one `put`, `change` or `remove` once per row of parameters, as a
    /// single transaction. Much faster than separate calls. Returns the total.
    pub fn exec_many(&self, source: &str, rows: &[Vec<Value>]) -> Result<u64, Error> {
        if rows.len() > MAX_MANY {
            return Err(Error::new("too many rows in one call"));
        }
        let prepared = self.prepared(source)?;
        // With written values refused, each `?` of a `put` is one column, in order.
        let blank = vec![Value::Nothing; rows.first().map_or(0, Vec::len)];
        if let Ok(Command::Put(name, pairs)) = prepared.bind(&blank, false) {
            return self.put_many(&name, &pairs, rows);
        }
        let mut parsed = Vec::with_capacity(rows.len());
        for params in rows {
            let command = prepared.bind(params, false)?;
            if !matches!(
                command,
                Command::Put(..) | Command::Change(..) | Command::Remove(..)
            ) {
                return Err(Error::new("only put, change and remove can repeat"));
            }
            parsed.push(command);
        }
        let outputs = self.all_or_nothing(parsed)?;
        Ok(outputs
            .iter()
            .map(|o| if let Output::Done(n) = o { *n } else { 0 })
            .sum())
    }

    fn put_many(
        &self,
        name: &str,
        pairs: &[(String, Value)],
        rows: &[Vec<Value>],
    ) -> Result<u64, Error> {
        let unavailable = || Error::new("database unavailable; restart the server");
        let mut inner = self.inner.write().map_err(|_| unavailable())?;
        if inner.broken {
            return Err(unavailable());
        }
        let table = inner.state.table(name)?;
        let places = pairs
            .iter()
            .map(|(n, _)| column(table, n)?.ok_or_else(|| Error::new("id cannot be set")))
            .collect::<Result<Vec<_>, _>>()?;
        let first = table.next_id;
        let result = inner.append_rows(&self.vault, name, &places, rows);
        if result.is_err() {
            // Ids were handed out in order, so everything from `first` is ours.
            let added = inner.state.table(name)?.next_id;
            for id in first..added {
                if inner.state.apply(Op::Del(name.to_string(), id)).is_err() {
                    inner.broken = true;
                }
            }
            if let Some(table) = inner.state.tables.get_mut(name) {
                table.next_id = first;
            }
        } else if inner.wasteful() && inner.tidy(&self.vault).is_err() {
            inner.tidy_at = inner.len * 2;
        }
        result
    }

    fn all_or_nothing(&self, parsed: Vec<Command>) -> Result<Vec<Output>, Error> {
        let unavailable = || Error::new("database unavailable; restart the server");
        let mut inner = self.inner.write().map_err(|_| unavailable())?;
        if inner.broken {
            return Err(unavailable());
        }
        let (mut body, mut undo) = (Vec::new(), Vec::new());
        let result = inner.transaction(&self.vault, parsed, &mut body, &mut undo);
        if result.is_err() {
            for (op, next_id) in undo.into_iter().rev() {
                let table = match &op {
                    Op::Put(name, ..) | Op::Del(name, _) => name.clone(),
                    _ => continue,
                };
                if inner.state.apply(op).is_err() {
                    inner.broken = true;
                }
                if let Some(t) = inner.state.tables.get_mut(&table) {
                    t.next_id = next_id;
                }
            }
        } else if inner.wasteful() && inner.tidy(&self.vault).is_err() {
            inner.tidy_at = inner.len * 2;
        }
        result
    }
}
