#![forbid(unsafe_code)]

use quill_core::{Db, Output, Role, Value, Vault};
use rustler::{types::atom::nil, Atom, Binary, Encoder, Env, OwnedBinary, ResourceArc, Term};

mod atoms {
    rustler::atoms! { read, write, admin, done, added, rows, ok }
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
fn unlock(path: String, passphrase: Binary) -> Result<ResourceArc<Key>, String> {
    Vault::open(path, passphrase.as_slice())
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
    } else if let Ok(n) = term.decode::<f64>() {
        Ok(Value::Real(n))
    } else if let Ok(s) = term.decode::<String>() {
        Ok(Value::Text(s))
    } else {
        Err("parameters must be nil, boolean, number or string".into())
    }
}

fn term<'a>(env: Env<'a>, v: &Value) -> Term<'a> {
    match v {
        Value::Nothing => nil().encode(env),
        Value::Bool(b) => b.encode(env),
        Value::Int(n) => n.encode(env),
        Value::Text(s) => s.encode(env),
        Value::Real(n) => n.encode(env),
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
    let role = parse_role(role)?;
    let params = params
        .into_iter()
        .map(value)
        .collect::<Result<Vec<_>, _>>()?;
    let result = if typed {
        db.0.run_typed(&command, &params, role)
    } else {
        db.0.run(&command, &params, role)
    };
    Ok(output(env, &result.map_err(|e| e.0)?))
}

fn output<'a>(env: Env<'a>, result: &Output) -> Term<'a> {
    match result {
        Output::Done(n) => (atoms::done(), n).encode(env),
        Output::Added(id) => (atoms::added(), id).encode(env),
        Output::Rows { columns, rows } => {
            let rows: Vec<Vec<Term>> = rows
                .iter()
                .map(|r| r.iter().map(|v| term(env, v)).collect())
                .collect();
            (atoms::rows(), columns, rows).encode(env)
        }
    }
}

fn parse_role(role: Atom) -> Result<Role, String> {
    if role == atoms::admin() {
        Ok(Role::Admin)
    } else if role == atoms::write() {
        Ok(Role::Write)
    } else if role == atoms::read() {
        Ok(Role::Read)
    } else {
        Err("unknown role".into())
    }
}

#[rustler::nif(schedule = "DirtyIo")]
fn batch<'a>(
    env: Env<'a>,
    db: ResourceArc<Handle>,
    commands: Vec<(String, Vec<Term<'a>>)>,
    role: Atom,
    typed: bool,
) -> Result<Vec<Term<'a>>, String> {
    let role = parse_role(role)?;
    let owned = commands
        .into_iter()
        .map(|(q, p)| Ok((q, p.into_iter().map(value).collect::<Result<Vec<_>, _>>()?)))
        .collect::<Result<Vec<_>, String>>()?;
    let borrowed: Vec<(&str, &[Value])> = owned
        .iter()
        .map(|(q, p)| (q.as_str(), p.as_slice()))
        .collect();
    let results = db.0.batch(&borrowed, role, typed).map_err(|e| e.0)?;
    Ok(results.iter().map(|r| output(env, r)).collect())
}

#[rustler::nif(schedule = "DirtyIo")]
fn backup(db: ResourceArc<Handle>, to: String) -> Result<Atom, String> {
    db.0.backup(to).map(|()| atoms::ok()).map_err(|e| e.0)
}

#[rustler::nif(schedule = "DirtyIo")]
fn rekey(path: String, old: String, new: String) -> Result<Atom, String> {
    Db::rekey(path, &old, &new)
        .map(|()| atoms::ok())
        .map_err(|e| e.0)
}

#[rustler::nif(schedule = "DirtyIo")]
fn change_passphrase(path: String, old: String, new: String) -> Result<Atom, String> {
    Db::change_passphrase(path, &old, &new)
        .map(|()| atoms::ok())
        .map_err(|e| e.0)
}

#[rustler::nif(schedule = "DirtyIo")]
fn add_recovery_key(path: String, passphrase: String) -> Result<String, String> {
    Db::add_recovery_key(path, &passphrase).map_err(|e| e.0)
}

#[rustler::nif(schedule = "DirtyIo")]
fn revoke_key(path: String, passphrase: String, secret: String) -> Result<Atom, String> {
    Db::revoke_key(path, &passphrase, &secret)
        .map(|()| atoms::ok())
        .map_err(|e| e.0)
}

#[rustler::nif]
fn anchor(db: ResourceArc<Handle>) -> Result<String, String> {
    db.0.anchor().map_err(|e| e.0)
}

rustler::init!("Elixir.Quill.Native");
