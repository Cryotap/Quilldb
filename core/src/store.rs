//! Tables, rows and indexes, stored as sorted entries in the engine.
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File, OpenOptions};
use std::path::Path;
use std::sync::{Arc, RwLock};

use crate::disk::{beside, io, private, sync_parent, Reader};
use crate::engine::{after, prefix, Batch, Catalog, Changes, Engine, Index, Table, MAX_RECORD, ROW_TAG};
use crate::lang::{prepare, Cmp, Command, Expr, Kind, Measure, Prepared};
use crate::segment::{Segment, INDEX_TAG};
use crate::*;

#[derive(Debug, PartialEq)]
pub enum Output {
    Done(u64),
    /// The `id` of the row that `put` added.
    Added(u64),
    Rows {
        columns: Vec<String>,
        rows: Vec<Vec<Value>>,
    },
}

const MAX_INDEXES: usize = 8;
const MAX_INDEX_COLUMNS: usize = 8;
const MAX_BATCH: usize = 100_000;
const CACHED: usize = 256;
const MAX_MANY: usize = 1_000_000;
/// Past this many matches an index is no better than reading the table.
const MAX_CANDIDATES: usize = 2_000_000;
/// Index entries sorted in memory at a time while building an index.
const INDEX_RUN: usize = 32 * 1024 * 1024;

struct Inner {
    engine: Engine,
    limit: u64,
}

pub struct Db {
    inner: RwLock<Inner>,
    // Commands already read. Holds text with `?`, never parameter values.
    cache: RwLock<HashMap<String, Arc<Prepared>>>,
    vault: Vault,
    _lock: File,
}

fn corrupt() -> Error {
    Error::new("database file is corrupt; restore it from a backup")
}

fn unavailable() -> Error {
    Error::new("database unavailable; close and reopen it")
}

fn too_large() -> Error {
    Error::new("change is too large; narrow the condition or use smaller batches")
}

// ---- encoding ----

fn encode_row(row: &[Value]) -> Vec<u8> {
    let size: usize = row
        .iter()
        .map(|v| 9 + if let Value::Text(s) = v { s.len() } else { 0 })
        .sum();
    let mut out = Vec::with_capacity(size);
    for v in row {
        match v {
            Value::Nothing => out.push(0),
            Value::Bool(b) => out.extend_from_slice(&[1, u8::from(*b)]),
            Value::Int(n) => {
                out.push(2);
                out.extend_from_slice(&n.to_le_bytes());
            }
            Value::Text(s) => {
                out.push(3);
                out.extend_from_slice(&(s.len() as u32).to_le_bytes());
                out.extend_from_slice(s.as_bytes());
            }
            Value::Real(n) => {
                out.push(4);
                out.extend_from_slice(&n.to_bits().to_le_bytes());
            }
        }
    }
    out
}

/// Columns added after a row was saved read as nothing.
fn decode_row(data: &[u8], columns: usize) -> Result<Vec<Value>, Error> {
    let mut r = Reader(data);
    let mut row = Vec::with_capacity(columns);
    while !r.0.is_empty() {
        row.push(match r.u8()? {
            0 => Value::Nothing,
            1 => Value::Bool(r.u8()? != 0),
            2 => Value::Int(r.u64()? as i64),
            3 => Value::Text(r.str()?),
            4 => {
                let n = f64::from_bits(r.u64()?);
                if !n.is_finite() {
                    return Err(corrupt());
                }
                Value::Real(n)
            }
            _ => return Err(corrupt()),
        });
    }
    if row.len() > columns {
        return Err(corrupt());
    }
    row.resize(columns, Value::Nothing);
    Ok(row)
}

fn row_key(table: &Table, id: u64) -> Vec<u8> {
    let mut key = prefix(ROW_TAG, table.id);
    key.extend_from_slice(&id.to_be_bytes());
    key
}

/// Adds the order-preserving bytes of one value. Every encoding ends where it
/// says it does, so values can be joined end to end and still sort in order.
fn put_value(key: &mut Vec<u8>, value: &Value) {
    match value {
        Value::Nothing => key.push(0),
        Value::Bool(b) => key.extend_from_slice(&[1, u8::from(*b)]),
        Value::Int(n) => {
            key.push(2);
            key.extend_from_slice(&((*n as u64) ^ (1 << 63)).to_be_bytes());
        }
        Value::Text(s) => {
            key.push(3);
            for &b in s.as_bytes() {
                key.push(b);
                if b == 0 {
                    key.push(255);
                }
            }
            key.extend_from_slice(&[0, 0]);
        }
        Value::Real(n) => {
            // Flip so that byte order is numeric order, negatives included.
            key.push(4);
            let bits = n.to_bits();
            let bits = if bits >> 63 == 1 { !bits } else { bits ^ (1 << 63) };
            key.extend_from_slice(&bits.to_be_bytes());
        }
    }
}

/// The start of every index key for `value` as the first indexed column.
fn value_key(index: u32, value: &Value) -> Vec<u8> {
    let mut key = prefix(INDEX_TAG, index);
    put_value(&mut key, value);
    key
}

/// The start of every index key whose first columns hold `values`.
fn values_key<'a>(index: u32, values: impl Iterator<Item = &'a Value>) -> Vec<u8> {
    let mut key = prefix(INDEX_TAG, index);
    for value in values {
        put_value(&mut key, value);
    }
    key
}

/// The part of an index key that names the indexed values, without the row.
fn tuple_key(index: &Index, row: &[Value]) -> Vec<u8> {
    values_key(index.id, index.cols.iter().map(|&c| &row[c]))
}

fn index_key(index: &Index, row: &[Value], id: u64) -> Vec<u8> {
    let mut key = tuple_key(index, row);
    key.extend_from_slice(&id.to_be_bytes());
    key
}

/// Whether any of the first `count` values in an index key is empty.
fn has_nothing(mut bytes: &[u8], count: usize) -> bool {
    for _ in 0..count {
        let Some((&tag, rest)) = bytes.split_first() else {
            return false;
        };
        bytes = match tag {
            0 => return true,
            1 => rest.get(1..).unwrap_or(&[]),
            2 | 4 => rest.get(8..).unwrap_or(&[]),
            3 => {
                let mut i = 0;
                while i < rest.len() {
                    if rest[i] == 0 {
                        if rest.get(i + 1) == Some(&255) {
                            i += 2;
                            continue;
                        }
                        i += 2;
                        break;
                    }
                    i += 1;
                }
                rest.get(i..).unwrap_or(&[])
            }
            _ => return false,
        };
    }
    false
}

fn id_in(key: &[u8]) -> Result<u64, Error> {
    let tail = key.len().checked_sub(8).ok_or_else(corrupt)?;
    Ok(u64::from_be_bytes(
        key[tail..].try_into().map_err(|_| corrupt())?,
    ))
}

fn size(values: &[Value]) -> usize {
    64 + values
        .iter()
        .map(|v| 32 + if let Value::Text(s) = v { s.len() } else { 0 })
        .sum::<usize>()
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
    match (kind, value) {
        (Kind::Real, Value::Real(n)) => n.is_finite(),
        (Kind::Real, Value::Int(_)) => true,
        _ => matches!(
            (kind, value),
            (_, Value::Nothing)
                | (Kind::Int, Value::Int(_))
                | (Kind::Text, Value::Text(_))
                | (Kind::Bool, Value::Bool(_))
        ),
    }
}

/// A whole number written for a decimal column is kept as a decimal, and
/// -0.0 is kept as 0.0 so equal numbers have one form.
fn coerce(kind: Kind, value: &Value) -> Value {
    match (kind, value) {
        (Kind::Real, Value::Int(n)) => Value::Real(*n as f64),
        (Kind::Real, Value::Real(n)) if *n == 0.0 => Value::Real(0.0),
        _ => value.clone(),
    }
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
            let coerced;
            let want = match (have, want) {
                (Value::Real(_), Value::Int(n)) => {
                    coerced = Value::Real(*n as f64);
                    &coerced
                }
                _ => want,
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

/// What the engine holds, plus changes not yet committed.
#[derive(Clone, Copy)]
struct View<'a> {
    engine: &'a Engine,
    pending: Option<&'a Changes>,
}

impl View<'_> {
    fn row(&self, table: &Table, id: u64) -> Result<Option<Vec<Value>>, Error> {
        let mut row = None;
        self.engine
            .get(self.pending, &row_key(table, id), &mut |data| {
                row = Some(decode_row(data, table.columns.len())?);
                Ok(())
            })?;
        Ok(row)
    }
}

/// How to find the rows a condition can match.
enum Plan {
    /// Read rows with ids in this range.
    Scan(u64, u64),
    /// Look up just these, in id order.
    Ids(Vec<u64>),
}

/// The index to use for a condition on column `i`: one over just that column
/// if there is one, otherwise one that starts with it.
fn leading(table: &Table, i: usize) -> Option<&Index> {
    let mut found = None;
    for index in &table.indexes {
        if index.cols[0] == i {
            if index.cols.len() == 1 {
                return Some(index);
            }
            found.get_or_insert(index);
        }
    }
    found
}

/// Uses an index over several columns when conditions fix its first columns.
fn plan_tuple(view: View, table: &Table, items: &[Expr]) -> Result<Option<Plan>, Error> {
    let mut fixed: Vec<(usize, Value)> = Vec::new();
    for item in items {
        if let Expr::Cmp(name, Cmp::Eq, want) = item {
            if let Some(i) = column(table, name)? {
                if *want != Value::Nothing {
                    fixed.push((i, coerce(table.columns[i].1, want)));
                }
            }
        }
    }
    // The index whose leading columns are fixed the furthest.
    let mut best: Option<(&Index, Vec<&Value>)> = None;
    for index in table.indexes.iter().filter(|x| x.cols.len() > 1) {
        let values: Vec<&Value> = index
            .cols
            .iter()
            .map_while(|c| fixed.iter().find(|f| f.0 == *c).map(|f| &f.1))
            .collect();
        if values.len() >= 2 && best.as_ref().is_none_or(|b| values.len() > b.1.len()) {
            best = Some((index, values));
        }
    }
    let Some((index, values)) = best else {
        return Ok(None);
    };
    let here = values_key(index.id, values.iter().copied());
    let exact = values.len() == index.cols.len();
    let mut ids = Vec::new();
    view.engine
        .scan(view.pending, &here, &after(&here), exact, &mut |key, _| {
            ids.push(id_in(key)?);
            Ok(ids.len() <= MAX_CANDIDATES)
        })?;
    if ids.len() > MAX_CANDIDATES {
        return Ok(None);
    }
    ids.sort_unstable();
    Ok(Some(Plan::Ids(ids)))
}

fn plan_for(view: View, table: &Table, expr: &Expr) -> Result<Option<Plan>, Error> {
    match expr {
        Expr::All(items) => {
            if let Some(plan) = plan_tuple(view, table, items)? {
                return Ok(Some(plan));
            }
            let mut range = None;
            for item in items {
                match plan_for(view, table, item)? {
                    Some(Plan::Ids(ids)) => return Ok(Some(Plan::Ids(ids))),
                    Some(found) => range = Some(found),
                    None => {}
                }
            }
            Ok(range)
        }
        Expr::Cmp(name, op, want) => {
            let Some(i) = column(table, name)? else {
                let Value::Int(n) = want else {
                    return Ok(None);
                };
                let n = u64::try_from(*n).unwrap_or(0);
                return Ok(match op {
                    Cmp::Eq => Some(Plan::Ids(vec![n])),
                    Cmp::Gt => Some(Plan::Scan(n.saturating_add(1), u64::MAX)),
                    Cmp::Ge => Some(Plan::Scan(n, u64::MAX)),
                    Cmp::Lt => Some(Plan::Scan(0, n)),
                    Cmp::Le => Some(Plan::Scan(0, n.saturating_add(1))),
                    Cmp::Ne | Cmp::Has => None,
                });
            };
            let Some(found) = leading(table, i) else {
                return Ok(None);
            };
            let (index, whole_value) = (found.id, found.cols.len() == 1);
            if *want == Value::Nothing {
                return Ok(None);
            }
            let want = &coerce(table.columns[i].1, want);
            let here = value_key(index, want);
            let whole = prefix(INDEX_TAG, index);
            let above_nothing = after(&value_key(index, &Value::Nothing));
            let (start, end) = match op {
                Cmp::Eq => (here.clone(), after(&here)),
                Cmp::Gt => (after(&here), after(&whole)),
                Cmp::Ge => (here, after(&whole)),
                Cmp::Lt => (above_nothing, here),
                Cmp::Le => (above_nothing, after(&here)),
                Cmp::Ne | Cmp::Has => return Ok(None),
            };
            let mut ids = Vec::new();
            // Filters know whole values only, not the start of a longer key.
            let exact = matches!(op, Cmp::Eq) && whole_value;
            view.engine
                .scan(view.pending, &start, &end, exact, &mut |key, _| {
                    ids.push(id_in(key)?);
                    Ok(ids.len() <= MAX_CANDIDATES)
                })?;
            if ids.len() > MAX_CANDIDATES {
                return Ok(None);
            }
            ids.sort_unstable();
            Ok(Some(Plan::Ids(ids)))
        }
        _ => Ok(None),
    }
}

/// Calls `visit` with each matching row in id order until it returns false.
fn select(
    view: View,
    table: &Table,
    when: Option<&Expr>,
    visit: &mut dyn FnMut(u64, Vec<Value>) -> Result<bool, Error>,
) -> Result<(), Error> {
    if let Some(e) = when {
        check(table, e)?;
    }
    let keep = |id: u64, row: &[Value]| when.is_none_or(|e| matches_row(table, id, row, e));
    let plan = match when {
        Some(e) => plan_for(view, table, e)?,
        None => None,
    };
    let (low, high) = match plan {
        Some(Plan::Ids(ids)) => {
            for id in ids {
                if let Some(row) = view.row(table, id)? {
                    if keep(id, &row) && !visit(id, row)? {
                        break;
                    }
                }
            }
            return Ok(());
        }
        Some(Plan::Scan(low, high)) => (low, high),
        None => (0, u64::MAX),
    };
    let end = match high {
        u64::MAX => after(&prefix(ROW_TAG, table.id)),
        high => row_key(table, high),
    };
    view.engine
        .scan(view.pending, &row_key(table, low), &end, false, &mut |key, data| {
            let id = id_in(key)?;
            let row = decode_row(data, table.columns.len())?;
            Ok(!keep(id, &row) || visit(id, row)?)
        })
}

fn duplicate() -> Error {
    Error::new("value must be unique")
}

fn single(name: &str, value: Value) -> Output {
    Output::Rows {
        columns: vec![name.into()],
        rows: vec![vec![value]],
    }
}

fn is_query(command: &Command) -> bool {
    matches!(
        command,
        Command::Tables
            | Command::Columns(..)
            | Command::Indexes(..)
            | Command::Find { .. }
            | Command::Count(..)
            | Command::Measure(..)
    )
}

fn table<'a>(catalog: &'a Catalog, name: &str) -> Result<&'a Table, Error> {
    catalog
        .tables
        .get(name)
        .ok_or_else(|| Error::new("no such table"))
}

#[allow(clippy::too_many_arguments)]
fn find(
    view: View,
    table: &Table,
    show: &[String],
    when: Option<&Expr>,
    sort: Option<&(String, bool)>,
    skip: usize,
    take: Option<usize>,
) -> Result<Output, Error> {
    let columns: Vec<String> = if show.is_empty() {
        std::iter::once("id".to_string())
            .chain(table.columns.iter().map(|c| c.0.clone()))
            .collect()
    } else {
        show.to_vec()
    };
    let places = columns
        .iter()
        .map(|name| column(table, name))
        .collect::<Result<Vec<_>, _>>()?;
    let by = sort
        .map(|(name, down)| column(table, name).map(|at| (at, *down)))
        .transpose()?;
    let project = |id: u64, row: &[Value]| -> Vec<Value> {
        places
            .iter()
            .map(|at| at.map_or(Value::Int(id as i64), |i| row[i].clone()))
            .collect()
    };
    let too_many = || Error::new("too many rows; add 'take'");
    let too_big = || Error::new("result too large; add 'take' or 'show'");
    let mut bytes = 0;
    let mut rows = Vec::new();
    let take = take.unwrap_or(usize::MAX);

    let Some((at, down)) = by else {
        // Already in order: stop as soon as enough rows are found.
        let mut passed = 0;
        if take > 0 {
            select(view, table, when, &mut |id, row| {
                if passed < skip {
                    passed += 1;
                    return Ok(true);
                }
                let out = project(id, &row);
                bytes += size(&out);
                if bytes > MAX_RESULT_BYTES {
                    return Err(too_big());
                }
                if rows.len() == MAX_RESULT_ROWS {
                    return Err(too_many());
                }
                rows.push(out);
                Ok(rows.len() < take)
            })?;
        }
        return Ok(Output::Rows { columns, rows });
    };

    // Sorted: keep only the best `skip + take` rows as we go.
    let wanted = skip.saturating_add(take);
    let order = |a: &(Value, u64, Vec<Value>), b: &(Value, u64, Vec<Value>)| -> Ordering {
        let first = a.0.cmp(&b.0).then_with(|| {
            // Equal values keep id order.
            if at.is_none() {
                a.1.cmp(&b.1)
            } else if down {
                b.1.cmp(&a.1)
            } else {
                a.1.cmp(&b.1)
            }
        });
        if down {
            first.reverse()
        } else {
            first
        }
    };
    let mut best: Vec<(Value, u64, Vec<Value>)> = Vec::new();
    let mut matched = 0usize;
    select(view, table, when, &mut |id, row| {
        matched += 1;
        if wanted == 0 {
            return Ok(false);
        }
        if take == usize::MAX && matched.saturating_sub(skip) > MAX_RESULT_ROWS {
            return Err(too_many());
        }
        let key = at.map_or(Value::Int(id as i64), |i| row[i].clone());
        let out = project(id, &row);
        bytes += size(&out);
        best.push((key, id, out));
        if best.len() >= wanted.saturating_mul(2).saturating_add(1024) {
            best.sort_unstable_by(order);
            best.truncate(wanted);
            bytes = best.iter().map(|b| size(&b.2)).sum();
        }
        if bytes > MAX_RESULT_BYTES {
            return Err(too_big());
        }
        Ok(true)
    })?;
    best.sort_unstable_by(order);
    best.truncate(wanted);
    best.drain(..skip.min(best.len()));
    if best.len() > MAX_RESULT_ROWS {
        return Err(too_many());
    }
    rows.extend(best.into_iter().map(|b| b.2));
    Ok(Output::Rows { columns, rows })
}

/// `counts` overrides the stored row counts inside a transaction.
fn query(
    view: View,
    command: &Command,
    counts: Option<&BTreeMap<String, (u64, u64)>>,
) -> Result<Output, Error> {
    let catalog = &view.engine.catalog;
    match command {
        Command::Count(name, when) => {
            let found = table(catalog, name)?;
            let mut n = 0u64;
            match when {
                Some(e) => select(view, found, Some(e), &mut |_, _| {
                    n += 1;
                    Ok(true)
                })?,
                None => n = counts.and_then(|c| c.get(name)).map_or(found.count, |c| c.1),
            }
            Ok(single("count", Value::Int(n as i64)))
        }
        Command::Measure(name, column_name, what, when) => {
            let table = table(catalog, name)?;
            let at = column(table, column_name)?;
            let kind = at.map_or(Kind::Int, |i| table.columns[i].1);
            if matches!(what, Measure::Total) && !matches!(kind, Kind::Int | Kind::Real) {
                return Err(Error::new("total works on numbers only"));
            }
            let mut sum = 0i64;
            let mut real_sum = 0f64;
            let mut held: Option<Value> = None;
            select(view, table, when.as_ref(), &mut |id, row| {
                let v = at.map_or(Value::Int(id as i64), |i| row[i].clone());
                if v == Value::Nothing {
                    return Ok(true);
                }
                match what {
                    Measure::Total => {
                        if let Value::Int(n) = v {
                            sum = sum
                                .checked_add(n)
                                .ok_or_else(|| Error::new("total is too large"))?;
                        } else if let Value::Real(n) = v {
                            real_sum += n;
                            if !real_sum.is_finite() {
                                return Err(Error::new("total is too large"));
                            }
                        }
                    }
                    Measure::Lowest => {
                        if held.as_ref().is_none_or(|h| v < *h) {
                            held = Some(v);
                        }
                    }
                    Measure::Highest => {
                        if held.as_ref().is_none_or(|h| v > *h) {
                            held = Some(v);
                        }
                    }
                }
                Ok(true)
            })?;
            let held = held.unwrap_or(Value::Nothing);
            Ok(match what {
                Measure::Total if kind == Kind::Real => single("total", Value::Real(real_sum)),
                Measure::Total => single("total", Value::Int(sum)),
                Measure::Lowest => single("lowest", held),
                Measure::Highest => single("highest", held),
            })
        }
        Command::Indexes(name) => {
            let found = table(catalog, name)?;
            let rows = found
                .indexes
                .iter()
                .map(|x| {
                    let names: Vec<&str> =
                        x.cols.iter().map(|&c| found.columns[c].0.as_str()).collect();
                    vec![Value::Text(names.join(",")), Value::Bool(x.unique)]
                })
                .collect();
            Ok(Output::Rows {
                columns: vec!["columns".into(), "unique".into()],
                rows,
            })
        }
        Command::Columns(name) => {
            let found = table(catalog, name)?;
            let mut rows = vec![vec![
                Value::Text("id".into()),
                Value::Text("int".into()),
                Value::Bool(true),
                Value::Bool(true),
            ]];
            for (i, (column, kind)) in found.columns.iter().enumerate() {
                let index = leading(found, i);
                rows.push(vec![
                    Value::Text(column.clone()),
                    Value::Text(
                        match kind {
                            Kind::Int => "int",
                            Kind::Text => "text",
                            Kind::Bool => "bool",
                            Kind::Real => "real",
                        }
                        .into(),
                    ),
                    Value::Bool(index.is_some()),
                    Value::Bool(index.is_some_and(|x| x.unique)),
                ]);
            }
            Ok(Output::Rows {
                columns: vec!["column".into(), "type".into(), "indexed".into(), "unique".into()],
                rows,
            })
        }
        Command::Tables => Ok(Output::Rows {
            columns: vec!["table".into()],
            rows: catalog
                .tables
                .keys()
                .map(|k| vec![Value::Text(k.clone())])
                .collect(),
        }),
        Command::Find {
            table: name,
            show,
            when,
            sort,
            skip,
            take,
        } => find(
            view,
            table(catalog, name)?,
            show,
            when.as_ref(),
            sort.as_ref(),
            *skip,
            *take,
        ),
        _ => Err(Error::new("not a query")),
    }
}

fn assign(table: &Table, row: &mut [Value], pairs: &[(String, Value)]) -> Result<(), Error> {
    for (name, value) in pairs {
        let i = column(table, name)?.ok_or_else(|| Error::new("id cannot be set"))?;
        if !fits(table.columns[i].1, value) {
            return Err(Error::new("wrong type for column"));
        }
        row[i] = coerce(table.columns[i].1, value);
    }
    Ok(())
}

// ---- changes ----

/// Changes being gathered for one commit.
#[derive(Default)]
struct Txn {
    changes: Changes,
    bytes: usize,
    /// Table name to (next id, row count).
    counters: BTreeMap<String, (u64, u64)>,
}

impl Txn {
    fn set(&mut self, key: Vec<u8>, value: Option<Vec<u8>>) -> Result<(), Error> {
        self.bytes += 16 + key.len() + value.as_ref().map_or(0, Vec::len);
        if self.bytes > MAX_RECORD {
            return Err(too_large());
        }
        self.changes.insert(key, value);
        Ok(())
    }

    fn counter(&self, name: &str, table: &Table) -> (u64, u64) {
        self.counters
            .get(name)
            .copied()
            .unwrap_or((table.next_id, table.count))
    }

    /// Refuses a value already held by another row under a unique index.
    fn unique(&self, engine: &Engine, index: &Index, row: &[Value], id: u64) -> Result<(), Error> {
        // Rows with an empty value in the index never clash, as in SQLite.
        if index.cols.iter().all(|&c| row[c] != Value::Nothing)
            && engine.taken(
                &self.changes,
                &tuple_key(index, row),
                &index_key(index, row, id),
            )?
        {
            return Err(duplicate());
        }
        Ok(())
    }

    /// Adds a new row and returns its id.
    fn put(
        &mut self,
        engine: &Engine,
        name: &str,
        table: &Table,
        row: &[Value],
    ) -> Result<u64, Error> {
        let (id, count) = self.counter(name, table);
        let next = id.checked_add(1).ok_or_else(|| Error::new("out of ids"))?;
        for index in &table.indexes {
            if index.unique {
                self.unique(engine, index, row, id)?;
            }
            self.set(index_key(index, row, id), Some(Vec::new()))?;
        }
        self.set(row_key(table, id), Some(encode_row(row)))?;
        match self.counters.get_mut(name) {
            Some(held) => *held = (next, count + 1),
            None => {
                self.counters.insert(name.to_string(), (next, count + 1));
            }
        }
        Ok(id)
    }

    /// Carries out `put`, `change` or `remove` on top of earlier changes.
    fn write(&mut self, inner: &Inner, command: Command) -> Result<Output, Error> {
        let engine = &inner.engine;
        let full = || engine.used() + self.bytes as u64 > inner.limit;
        match command {
            Command::Put(name, pairs) => {
                if full() {
                    return Err(Error::new("database is full"));
                }
                let table = table(&engine.catalog, &name)?;
                let mut row = vec![Value::Nothing; table.columns.len()];
                assign(table, &mut row, &pairs)?;
                Ok(Output::Added(self.put(engine, &name, table, &row)?))
            }
            Command::Change(name, pairs, when) => {
                if full() {
                    return Err(Error::new("database is full"));
                }
                let table = table(&engine.catalog, &name)?;
                assign(
                    table,
                    &mut vec![Value::Nothing; table.columns.len()],
                    &pairs,
                )?;
                let found = self.matching(engine, table, when.as_ref())?;
                let n = found.len() as u64;
                // Take the old index entries out first, so values may swap.
                for (id, old) in &found {
                    for index in &table.indexes {
                        self.set(index_key(index, old, *id), None)?;
                    }
                }
                for (id, mut row) in found {
                    assign(table, &mut row, &pairs)?;
                    for index in &table.indexes {
                        if index.unique {
                            self.unique(engine, index, &row, id)?;
                        }
                        self.set(index_key(index, &row, id), Some(Vec::new()))?;
                    }
                    self.set(row_key(table, id), Some(encode_row(&row)))?;
                }
                Ok(Output::Done(n))
            }
            Command::Remove(name, when) => {
                let table = table(&engine.catalog, &name)?;
                let (next_id, count) = self.counter(&name, table);
                let found = self.matching(engine, table, when.as_ref())?;
                let n = found.len() as u64;
                for (id, old) in found {
                    for index in &table.indexes {
                        self.set(index_key(index, &old, id), None)?;
                    }
                    self.set(row_key(table, id), None)?;
                }
                self.counters.insert(name, (next_id, count.saturating_sub(n)));
                Ok(Output::Done(n))
            }
            _ => Err(Error::new("that command cannot be used in a batch")),
        }
    }

    fn matching(
        &self,
        engine: &Engine,
        table: &Table,
        when: Option<&Expr>,
    ) -> Result<Vec<(u64, Vec<Value>)>, Error> {
        let view = View {
            engine,
            pending: Some(&self.changes),
        };
        let mut found = Vec::new();
        let mut bytes = 0;
        select(view, table, when, &mut |id, row| {
            bytes += size(&row);
            if bytes > MAX_RECORD {
                return Err(too_large());
            }
            found.push((id, row));
            Ok(true)
        })?;
        Ok(found)
    }

    fn commit(self, engine: &mut Engine) -> Result<(), Error> {
        if self.changes.is_empty() {
            return Ok(());
        }
        let counters: Vec<(String, u64, u64)> = self
            .counters
            .into_iter()
            .map(|(name, (next, count))| (name, next, count))
            .collect();
        engine.commit(&counters, Batch::Sorted(self.changes))
    }
}

/// `make`, `scrap`, `grow`, `index`, `unique` and `remove ... everything`
/// change the catalog, and are saved by writing a new manifest.
fn restructure(inner: &mut Inner, command: Command) -> Result<Output, Error> {
    let engine = &inner.engine;
    let mut catalog = engine.catalog.clone();
    let mut extra = Vec::new();
    let mut done = 0;
    match command {
        Command::Make(name, columns) => {
            if catalog.tables.contains_key(&name) {
                return Err(Error::new("table already exists"));
            }
            if catalog.tables.len() >= MAX_TABLES || columns.len() > MAX_COLUMNS {
                return Err(Error::new("too many tables or columns"));
            }
            for (i, (column, _)) in columns.iter().enumerate() {
                if column == "id" || columns[..i].iter().any(|c| c.0 == *column) {
                    return Err(Error::new("duplicate or reserved column name"));
                }
            }
            let table = Table {
                id: catalog.new_id()?,
                columns,
                next_id: 1,
                count: 0,
                indexes: Vec::new(),
            };
            catalog.tables.insert(name, table);
        }
        Command::Scrap(name) => {
            catalog
                .tables
                .remove(&name)
                .ok_or_else(|| Error::new("no such table"))?;
        }
        Command::Grow(name, column_name, kind) => {
            let mut table = table(&catalog, &name)?.clone();
            if column_name == "id" || table.columns.iter().any(|c| c.0 == column_name) {
                return Err(Error::new("duplicate or reserved column name"));
            }
            if table.columns.len() >= MAX_COLUMNS {
                return Err(Error::new("too many tables or columns"));
            }
            table.columns.push((column_name, kind));
            catalog.tables.insert(name, table);
        }
        Command::Remove(name, None) => {
            // Fresh ids orphan every old entry at once, however many there are.
            let mut table = table(&catalog, &name)?.clone();
            done = table.count;
            table.id = catalog.new_id()?;
            table.count = 0;
            for index in &mut table.indexes {
                index.id = catalog.new_id()?;
            }
            catalog.tables.insert(name, table);
        }
        Command::Index(name, column_names, unique) => {
            let mut table = table(&catalog, &name)?.clone();
            if column_names.len() > MAX_INDEX_COLUMNS {
                return Err(Error::new("too many columns in one index"));
            }
            let mut cols = Vec::new();
            for column_name in &column_names {
                let i = column(&table, column_name)?
                    .ok_or_else(|| Error::new("id is already indexed"))?;
                if cols.contains(&i) {
                    return Err(Error::new("a column can only be named once"));
                }
                cols.push(i);
            }
            if table.indexes.iter().any(|x| x.cols == cols) {
                return Err(Error::new("column is already indexed"));
            }
            if table.indexes.len() >= MAX_INDEXES {
                return Err(Error::new("too many indexes"));
            }
            let index = Index {
                id: catalog.new_id()?,
                cols,
                unique,
            };
            extra = build_index(engine, &table, &index)?;
            table.indexes.push(index);
            catalog.tables.insert(name, table);
        }
        _ => return Err(Error::new("not a write")),
    }
    inner.engine.count_change();
    inner.engine.checkpoint(catalog, extra, None)?;
    // The change is saved; merging can be tried again later if it fails.
    let _ = inner.engine.compact();
    Ok(Output::Done(done))
}

/// Writes the entries for a new index, a bounded run at a time.
fn build_index(
    engine: &Engine,
    table: &Table,
    index: &Index,
) -> Result<Vec<Arc<Segment>>, Error> {
    let view = View {
        engine,
        pending: None,
    };
    let mut segments = Vec::new();
    let mut keys = Vec::new();
    let mut bytes = 0;
    let mut save = |keys: &mut Vec<Vec<u8>>| -> Result<(), Error> {
        keys.sort_unstable();
        segments.extend(engine.write_keys(&segments, keys)?);
        keys.clear();
        Ok(())
    };
    select(view, table, None, &mut |id, row| {
        let key = index_key(index, &row, id);
        bytes += key.len() + 24;
        keys.push(key);
        if bytes >= INDEX_RUN {
            save(&mut keys)?;
            bytes = 0;
        }
        Ok(true)
    })?;
    save(&mut keys)?;
    if index.unique {
        let head = prefix(INDEX_TAG, index.id).len();
        let mut last = Vec::new();
        engine.scan_unlisted(&segments, &mut |key| {
            let value = &key[..key.len() - 8];
            if value == last.as_slice() && !has_nothing(&value[head..], index.cols.len()) {
                return Err(duplicate());
            }
            last.clear();
            last.extend_from_slice(value);
            Ok(true)
        })?;
    }
    Ok(segments)
}

fn from_env(name: &str) -> Option<usize> {
    std::env::var(name)
        .ok()?
        .parse::<usize>()
        .ok()
        .map(|mb| mb.saturating_mul(1024 * 1024))
}

fn load(vault: &Vault, file: File) -> Result<Engine, Error> {
    let cache = from_env("QUILL_CACHE_MB").unwrap_or(DEFAULT_CACHE_BYTES);
    Engine::open(vault, file, cache)
}

/// Creates a new file that must not already exist, and fills it.
fn copy(engine: &Engine, vault: &Vault, to: &Path) -> Result<(), Error> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = options.open(to).map_err(|e| match e.kind() {
        std::io::ErrorKind::AlreadyExists => Error::new("backup file already exists"),
        _ => io(e),
    })?;
    let written = engine.copy_to(file, vault).and_then(|()| sync_parent(to));
    if written.is_err() {
        let _ = fs::remove_file(to);
    }
    written
}

/// Rewrite the file with live data only, then atomically swap it in.
fn tidy(inner: &mut Inner, vault: &Vault) -> Result<(), Error> {
    let path = vault.path();
    let temp = beside(path, ".new");
    let _ = fs::remove_file(&temp);
    copy(&inner.engine, vault, &temp)?;
    let fresh = load(vault, private(&temp)?)?;
    fs::rename(&temp, path).map_err(io)?;
    inner.engine = fresh;
    if let Err(e) = sync_parent(path) {
        inner.engine.broken = true;
        return Err(e);
    }
    Ok(())
}

impl Db {
    /// Opens the database file at `path`, creating it if needed.
    ///
    /// ```no_run
    /// # fn main() -> Result<(), quill_core::Error> {
    /// let db = quill_core::Db::connect("app.quill", "a long random passphrase")?;
    /// db.exec("make users (name text)", &[])?;
    /// db.exec("put users name = ?", &["Ann".into()])?;
    /// println!("{:?}", db.exec("find users", &[])?);
    /// # Ok(())
    /// # }
    /// ```
    pub fn connect(path: impl AsRef<Path>, passphrase: &str) -> Result<Db, Error> {
        Db::open(&Vault::open(path, passphrase.as_bytes())?)
    }

    /// Runs one command with full rights. Values go in `params`, one per `?`.
    pub fn exec(&self, command: &str, params: &[Value]) -> Result<Output, Error> {
        self.run(command, params, Role::Admin)
    }

    pub fn open(vault: &Vault) -> Result<Db, Error> {
        let vault = vault.clone();
        let path = vault.path();
        let lock = private(&beside(path, ".lock"))?;
        lock.try_lock()
            .map_err(|_| Error::new("database is already open elsewhere"))?;
        let engine = load(&vault, private(path)?)?;
        let limit = from_env("QUILL_MAX_MB").map_or(u64::MAX, |n| n as u64);
        Ok(Db {
            cache: RwLock::default(),
            inner: RwLock::new(Inner { engine, limit }),
            vault,
            _lock: lock,
        })
    }

    /// Copy the database to a new file while it stays in use. The copy opens
    /// with the same passphrase. Readers carry on; writes wait until it is done.
    pub fn backup(&self, to: impl AsRef<Path>) -> Result<(), Error> {
        let inner = self.reading()?;
        copy(&inner.engine, &self.vault, to.as_ref())
    }

    /// Where the newest changes sit in the file. For tests only.
    #[doc(hidden)]
    pub fn log_span(&self) -> Result<(u64, u64), Error> {
        Ok(self.reading()?.engine.log_span())
    }

    /// Counters for monitoring: sizes, files on disk, cache hits and misses.
    pub fn stats(&self) -> Result<crate::Stats, Error> {
        Ok(self.reading()?.engine.stats())
    }

    /// Opens a database with a raw 32-byte key your own code obtained from a
    /// key-management service or hardware module (see `add_raw_key`).
    pub fn connect_raw(path: impl AsRef<Path>, key: &[u8; 32]) -> Result<Db, Error> {
        Db::open(&Vault::open_raw(path, key)?)
    }

    /// Lets a raw 32-byte key open the database as well as the passphrase.
    /// The key must be random and secret. The database must be closed.
    pub fn add_raw_key(path: impl AsRef<Path>, passphrase: &str, key: &[u8; 32]) -> Result<(), Error> {
        Vault::add_raw_key(path, passphrase.as_bytes(), key)
    }

    /// Changes the passphrase instantly, without rewriting any data. The
    /// database must be closed. Use `rekey` to also replace the data key.
    pub fn change_passphrase(path: impl AsRef<Path>, old: &str, new: &str) -> Result<(), Error> {
        Vault::change_passphrase(path, old.as_bytes(), new.as_bytes())
    }

    /// Adds a random recovery key that opens the database like a passphrase.
    /// Print it and store it somewhere safe. The database must be closed.
    pub fn add_recovery_key(path: impl AsRef<Path>, passphrase: &str) -> Result<String, Error> {
        Vault::add_recovery_key(path, passphrase.as_bytes())
    }

    /// Removes the passphrase or recovery key `secret`; `passphrase` must be
    /// a different working one. The database must be closed.
    pub fn revoke_key(path: impl AsRef<Path>, passphrase: &str, secret: &str) -> Result<(), Error> {
        Vault::revoke_key(path, passphrase.as_bytes(), secret.as_bytes())
    }

    /// Changes the passphrase of the database at `path` (and of its `.users`
    /// file, if there is one) by writing a new file under the new key and
    /// swapping it in. The database must not be open elsewhere. Take a backup
    /// first. Data is never decrypted to disk.
    pub fn rekey(path: impl AsRef<Path>, old: &str, new: &str) -> Result<(), Error> {
        let path = path.as_ref();
        let old_vault = Vault::open(path, old.as_bytes())?;
        let new_vault = Vault::fresh(path, new.as_bytes())?;
        let db = Db::open(&old_vault)?;
        let temp = beside(path, ".rekey");
        let _ = fs::remove_file(&temp);
        {
            let inner = db.reading()?;
            copy(&inner.engine, &new_vault, &temp)?;
        }
        let users = beside(path, ".users");
        let users_temp = beside(path, ".users.rekey");
        let has_users = users.exists();
        if has_users {
            let sealed = fs::read(&users).map_err(io)?;
            let plain = old_vault.unseal(b"users", &sealed)?;
            let fresh = new_vault.seal(b"users", &plain)?;
            fs::write(&users_temp, fresh).map_err(io)?;
        }
        // Check the copy opens with the new passphrase before swapping.
        drop(Db::open(&Vault::open(&temp, new.as_bytes())?)?);
        let _ = fs::remove_file(beside(&temp, ".lock"));
        drop(db);
        if has_users {
            fs::rename(&users_temp, &users).map_err(io)?;
        }
        fs::rename(&temp, path).map_err(io)?;
        sync_parent(path)
    }

    /// Runs `body` as one transaction: it can read, decide in your own code,
    /// then write, and everything is saved together or not at all. Other
    /// writers wait while it runs, so keep it short. Returns what `body` returns;
    /// an error from `body` discards its changes.
    pub fn transaction<T>(
        &self,
        role: Role,
        body: impl FnOnce(&mut Transaction) -> Result<T, Error>,
    ) -> Result<T, Error> {
        if role < Role::Write {
            return Err(Error::new("permission denied"));
        }
        let mut inner = self.writing()?;
        let mut tx = Transaction {
            db: self,
            inner: &inner,
            txn: Txn::default(),
            role,
            used: 0,
        };
        let result = body(&mut tx)?;
        let txn = tx.txn;
        txn.commit(&mut inner.engine)?;
        Ok(result)
    }

    /// A short text to keep somewhere an attacker cannot reach (another
    /// machine, a ticket system). Store a fresh one now and then; each is
    /// valid for ever.
    pub fn anchor(&self) -> Result<String, Error> {
        let (lineage, commits) = self.reading()?.engine.history();
        let hex: String = lineage.iter().map(|b| format!("{b:02x}")).collect();
        Ok(format!("q1-{hex}-{commits}"))
    }

    /// Like `connect`, but refuses a file that is older than `anchor`: one
    /// that was rolled back, had its newest records cut off, or is a
    /// different database. Use an anchor from `anchor()`.
    pub fn connect_checked(
        path: impl AsRef<Path>,
        passphrase: &str,
        anchor: &str,
    ) -> Result<Db, Error> {
        let bad = || Error::new("anchor is not valid");
        let mut parts = anchor.trim().splitn(3, '-');
        if parts.next() != Some("q1") {
            return Err(bad());
        }
        let hex = parts.next().ok_or_else(bad)?;
        let wanted: u64 = parts.next().ok_or_else(bad)?.parse().map_err(|_| bad())?;
        let db = Db::connect(path, passphrase)?;
        let (lineage, commits) = db.reading()?.engine.history();
        let have: String = lineage.iter().map(|b| format!("{b:02x}")).collect();
        if have != hex {
            return Err(Error::new("this is not the database the anchor was made for"));
        }
        if commits < wanted {
            return Err(Error::new(
                "database is older than the anchor: it may have been rolled back",
            ));
        }
        Ok(db)
    }

    fn reading(&self) -> Result<std::sync::RwLockReadGuard<'_, Inner>, Error> {
        let inner = self.inner.read().map_err(|_| unavailable())?;
        if inner.engine.broken {
            return Err(unavailable());
        }
        Ok(inner)
    }

    fn writing(&self) -> Result<std::sync::RwLockWriteGuard<'_, Inner>, Error> {
        let inner = self.inner.write().map_err(|_| unavailable())?;
        if inner.engine.broken {
            return Err(unavailable());
        }
        Ok(inner)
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
            Command::Tables
            | Command::Columns(..)
            | Command::Indexes(..)
            | Command::Find { .. }
            | Command::Count(..)
            | Command::Measure(..) => {
                Role::Read
            }
            Command::Put(..) | Command::Change(..) | Command::Remove(..) => Role::Write,
            Command::Make(..)
            | Command::Scrap(..)
            | Command::Index(..)
            | Command::Grow(..)
            | Command::Tidy => Role::Admin,
        };
        if role < needed {
            return Err(Error::new("permission denied"));
        }
        if needed == Role::Read {
            let inner = self.reading()?;
            let view = View {
                engine: &inner.engine,
                pending: None,
            };
            return query(view, &command, None);
        }
        let mut inner = self.writing()?;
        match command {
            Command::Tidy => {
                tidy(&mut inner, &self.vault)?;
                Ok(Output::Done(0))
            }
            Command::Put(..) | Command::Change(..) | Command::Remove(_, Some(_)) => {
                let mut txn = Txn::default();
                let output = txn.write(&inner, command)?;
                txn.commit(&mut inner.engine)?;
                Ok(output)
            }
            other => restructure(&mut inner, other),
        }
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
                ref c if is_query(c) => Role::Read,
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
            .map(|o| match o {
                Output::Done(n) => *n,
                Output::Added(_) => 1,
                Output::Rows { .. } => 0,
            })
            .sum())
    }

    fn put_many(
        &self,
        name: &str,
        pairs: &[(String, Value)],
        rows: &[Vec<Value>],
    ) -> Result<u64, Error> {
        let mut inner = self.writing()?;
        if inner.engine.used() > inner.limit {
            return Err(Error::new("database is full"));
        }
        let table = table(&inner.engine.catalog, name)?;
        let places = pairs
            .iter()
            .map(|(n, _)| column(table, n)?.ok_or_else(|| Error::new("id cannot be set")))
            .collect::<Result<Vec<_>, _>>()?;
        let mut row = vec![Value::Nothing; table.columns.len()];
        if !table.indexes.iter().any(|i| i.unique) {
            // Nothing to check against other rows: gather the entries in a
            // plain list, which is cheaper than keeping them sorted.
            let (mut next, count) = (table.next_id, table.count);
            let mut list = Vec::with_capacity(rows.len() * (1 + table.indexes.len()));
            let mut bytes = 0usize;
            for params in rows {
                if params.len() != places.len() {
                    return Err(Error::new("wrong number of parameters"));
                }
                for (&i, value) in places.iter().zip(params) {
                    if !fits(table.columns[i].1, value) {
                        return Err(Error::new("wrong type for column"));
                    }
                    if matches!(value, Value::Text(s) if s.len() > MAX_TEXT) {
                        return Err(Error::new("text is too long"));
                    }
                    row[i] = coerce(table.columns[i].1, value);
                }
                let id = next;
                next = next.checked_add(1).ok_or_else(|| Error::new("out of ids"))?;
                for index in &table.indexes {
                    let key = index_key(index, &row, id);
                    bytes += 16 + key.len();
                    list.push((key, Some(Vec::new())));
                }
                let (key, data) = (row_key(table, id), encode_row(&row));
                bytes += 32 + key.len() + data.len();
                list.push((key, Some(data)));
                if bytes > MAX_RECORD {
                    return Err(too_large());
                }
            }
            if inner.engine.used() + bytes as u64 > inner.limit {
                return Err(Error::new("database is full"));
            }
            let counters = [(name.to_string(), next, count + rows.len() as u64)];
            inner.engine.commit(&counters, Batch::Listed(list))?;
            return Ok(rows.len() as u64);
        }
        let mut txn = Txn::default();
        for params in rows {
            if params.len() != places.len() {
                return Err(Error::new("wrong number of parameters"));
            }
            for (&i, value) in places.iter().zip(params) {
                if !fits(table.columns[i].1, value) {
                    return Err(Error::new("wrong type for column"));
                }
                if matches!(value, Value::Text(s) if s.len() > MAX_TEXT) {
                    return Err(Error::new("text is too long"));
                }
                row[i] = coerce(table.columns[i].1, value);
            }
            txn.put(&inner.engine, name, table, &row)?;
            if inner.engine.used() + txn.bytes as u64 > inner.limit {
                return Err(Error::new("database is full"));
            }
        }
        txn.commit(&mut inner.engine)?;
        Ok(rows.len() as u64)
    }

    fn all_or_nothing(&self, parsed: Vec<Command>) -> Result<Vec<Output>, Error> {
        let mut inner = self.writing()?;
        let mut txn = Txn::default();
        let mut outputs = Vec::with_capacity(parsed.len());
        let mut result_bytes = 0;
        for command in parsed {
            if is_query(&command) {
                let view = View {
                    engine: &inner.engine,
                    pending: Some(&txn.changes),
                };
                let output = query(view, &command, Some(&txn.counters))?;
                if let Output::Rows { rows, .. } = &output {
                    result_bytes += rows.iter().map(|r| size(r)).sum::<usize>();
                    if result_bytes > MAX_RESULT_BYTES {
                        return Err(Error::new("result too large; add 'take' or 'show'"));
                    }
                }
                outputs.push(output);
            } else {
                outputs.push(txn.write(&inner, command)?);
            }
        }
        txn.commit(&mut inner.engine)?;
        Ok(outputs)
    }
}

/// Commands inside `Db::transaction`. Reads see this transaction's own writes.
pub struct Transaction<'a> {
    db: &'a Db,
    inner: &'a Inner,
    txn: Txn,
    role: Role,
    used: usize,
}

impl Transaction<'_> {
    /// Runs `find`, `count`, `total`, `lowest`, `highest`, `put`, `change` or
    /// `remove`. Values go in `params`, as with `Db::run`.
    pub fn run(&mut self, source: &str, params: &[Value]) -> Result<Output, Error> {
        let command = self.db.prepared(source)?.bind(params, false)?;
        if is_query(&command) {
            let view = View {
                engine: &self.inner.engine,
                pending: Some(&self.txn.changes),
            };
            let output = query(view, &command, Some(&self.txn.counters))?;
            if let Output::Rows { rows, .. } = &output {
                self.used += rows.iter().map(|r| size(r)).sum::<usize>();
                if self.used > MAX_RESULT_BYTES {
                    return Err(Error::new("result too large; add 'take' or 'show'"));
                }
            }
            return Ok(output);
        }
        match command {
            Command::Put(..) | Command::Change(..) | Command::Remove(..) => {
                self.txn.write(self.inner, command)
            }
            _ => Err(Error::new("that command cannot be used in a transaction")),
        }
    }

    pub fn role(&self) -> Role {
        self.role
    }
}
