#![forbid(unsafe_code)]

use quill_core::{Db, Output, Role, Value, Vault};
use rustler::{types::atom::nil, Atom, Binary, Encoder, Env, OwnedBinary, ResourceArc, Term};

mod atoms {
    rustler::atoms! { read, write, admin, done, rows }
}

struct Handle(Db);

#[rustler::resource_impl]
impl rustler::Resource for Handle {}

struct Key(Vault);

#[rustler::resource_impl]
impl rustler::Resource for Key {}

fn binary<'a>(env: Env<'a>, bytes: &[u8]) -> Result<Binary<'a>, String> {
    let mut out = OwnedBinary::new(bytes.len()).ok_or("out of memory")?;
    out.as_mut_slice().copy_from_slice(bytes);
    Ok(out.release(env))
}

#[rustler::nif(schedule = "DirtyCpu")]
fn unlock(dir: String, passphrase: Binary) -> Result<ResourceArc<Key>, String> {
    Vault::open(dir, passphrase.as_slice())
        .map(|v| ResourceArc::new(Key(v)))
        .map_err(|e| e.0)
}

#[rustler::nif]
fn seal<'a>(env: Env<'a>, key: ResourceArc<Key>, plain: Binary) -> Result<Binary<'a>, String> {
    let sealed = key.0.seal(b"users", plain.as_slice()).map_err(|e| e.0)?;
    binary(env, &sealed)
}

#[rustler::nif]
fn unseal<'a>(env: Env<'a>, key: ResourceArc<Key>, sealed: Binary) -> Result<Binary<'a>, String> {
    let plain = key.0.unseal(b"users", sealed.as_slice()).map_err(|e| e.0)?;
    binary(env, &plain)
}

fn value(term: Term) -> Result<Value, String> {
    if let Ok(atom) = term.decode::<Atom>() {
        if atom == nil() {
            return Ok(Value::Nothing);
        }
    }
    if let Ok(b) = term.decode::<bool>() {
        Ok(Value::Bool(b))
    } else if let Ok(n) = term.decode::<i64>() {
        Ok(Value::Int(n))
    } else if let Ok(s) = term.decode::<String>() {
        Ok(Value::Text(s))
    } else {
        Err("parameters must be nil, boolean, 64-bit integer or string".into())
    }
}

fn term<'a>(env: Env<'a>, v: &Value) -> Term<'a> {
    match v {
        Value::Nothing => nil().encode(env),
        Value::Bool(b) => b.encode(env),
        Value::Int(n) => n.encode(env),
        Value::Text(s) => s.encode(env),
    }
}

#[rustler::nif(schedule = "DirtyIo")]
fn open(key: ResourceArc<Key>) -> Result<ResourceArc<Handle>, String> {
    Db::open(&key.0)
        .map(|db| ResourceArc::new(Handle(db)))
        .map_err(|e| e.0)
}

#[rustler::nif(schedule = "DirtyIo")]
fn run<'a>(
    env: Env<'a>,
    db: ResourceArc<Handle>,
    command: String,
    params: Vec<Term<'a>>,
    role: Atom,
    typed: bool,
) -> Result<Term<'a>, String> {
    let role = if role == atoms::admin() {
        Role::Admin
    } else if role == atoms::write() {
        Role::Write
    } else if role == atoms::read() {
        Role::Read
    } else {
        return Err("unknown role".into());
    };
    let params = params
        .into_iter()
        .map(value)
        .collect::<Result<Vec<_>, _>>()?;
    let result = if typed {
        db.0.run_typed(&command, &params, role)
    } else {
        db.0.run(&command, &params, role)
    };
    match result.map_err(|e| e.0)? {
        Output::Done(n) => Ok((atoms::done(), n).encode(env)),
        Output::Rows { columns, rows } => {
            let rows: Vec<Vec<Term>> = rows
                .iter()
                .map(|r| r.iter().map(|v| term(env, v)).collect())
                .collect();
            Ok((atoms::rows(), columns, rows).encode(env))
        }
    }
}

rustler::init!("Elixir.Quill.Native");
