# Quill

A small database with its own language: a Rust engine, bridged by Rustler to an
Elixir TLS server.

**Start here:** [Usage guide](docs/USAGE.md) · [API reference](docs/API.md)

## Language

Looks like what SQLite users know (not full SQL; no joins or subqueries):

    CREATE TABLE users (name TEXT, age INTEGER, active BOOLEAN);
    INSERT INTO users (name, age, active) VALUES (?, ?, ?);
    SELECT name, age FROM users WHERE age >= ? ORDER BY age DESC LIMIT 10;
    UPDATE users SET age = ? WHERE id = ?;
    DELETE FROM users WHERE name = ?;

The shorter original words work too:

    make users (name text, age int, active bool)
    put users name = "Ann", age = 31, active = yes
    find users
    find users show name, age when age >= 18 and not active = no sort age down take 10
    change users to age = 32 when id = 1
    remove users when name has "nn"
    remove users everything
    tables
    scrap users
    tidy                      (rewrite the file with live data only)

Every row has an automatic `id`. Missing values are `nothing`. Conditions use
`= != < <= > >= has and or not ( )`. `?` takes a parameter.

## Quickest start: Rust only

No server, Elixir, Erlang or OpenSSL. Add to `Cargo.toml`:

    [dependencies]
    quill_core = { git = "https://github.com/Cryotap/Quilldb" }

Then:

    use quill_core::Db;

    fn main() -> Result<(), quill_core::Error> {
        // Load the passphrase from somewhere safe; do not put it in your code.
        let key = std::env::var("QUILL_KEY").expect("set QUILL_KEY");
        let db = Db::connect("app.quill", &key)?;
        db.exec("make users (name text)", &[])?; // first run only
        db.exec("put users name = ?", &["Ann".into()])?;
        println!("{:?}", db.exec("find users", &[])?);
        Ok(())
    }

Everything below about Elixir is only needed for Elixir apps or the network server.

## Other languages

Quill builds as a C library (`ffi/`, header `ffi/include/quill.h`), so any
language that can call C can use it. Wrappers for Python, PHP, Go, Java (22+) and
Node.js (all tested in CI on Linux, Windows and macOS) and a C example are in `bindings/`; the
usage guide has a table with what each needs. Other languages need a small wrapper.

To get the library without installing Rust, open the latest successful run under
**Actions** on GitHub and download the file for your system. Or build it:

    cd ffi && cargo build --release      # result in ffi/target/release/

For Python, put the downloaded files together. `_quillfast` is the fast compiled
module (Python 3.10+); without it, `quill.py` uses the plain library and lookups
are about three times slower. To build the module yourself:

    cd bindings/python && pip install setuptools && python setup.py build_ext --inplace

Then:

    import os, quill

    with quill.connect("app.quill", os.environ["QUILL_KEY"]) as db:
        db.execute("make users (name text, age int)")          # first run only
        db.execute("put users name = ?, age = ?", ["Ann", 31])
        db.executemany("put users name = ?", [["Bo"], ["Cy"]])  # fast, all-or-nothing
        print(db.execute("find users when age > ?", [18]))      # [(1, 'Ann', 31)]

Calls made through a binding run with full rights.

## Injection protection

Applications send values separately:

    Quill.Client.query(socket, "find users when name = ?", [name])

`query` refuses values written inside the command, so input glued into it by
mistake cannot add conditions. The shell uses `typed`, which allows them; never
use `typed` with untrusted input. Table and column names cannot be parameters, so
choose those from a fixed list in your code.

## Do I need a server?

No. Inside an Elixir app, use it like SQLite:

    {:ok, db} = Quill.open("app.quill", passphrase)
    Quill.run(db, "put users name = ?", ["Ann"])

Only one program can have a database open at a time. `mix quill.serve` is
optional, for when other programs or computers need to connect.

## Run it

Needs Rust 1.89+, Elixir 1.18+, Erlang/OTP 27 and the `openssl` command.

    mix deps.get
    mix quill.certs                      # add host names or IPs for remote clients
    export QUILL_KEY='a long random passphrase, 16+ bytes'   # encrypts the data
    export QUILL_PASSWORD='a long unique password'
    mix quill.user add alice admin
    mix quill.serve                      # 127.0.0.1:7878 only
    mix quill.shell alice                # in another terminal

To serve several networks, repeat `--listen`:

    mix quill.serve --listen 127.0.0.1:7878 --listen 192.168.1.10:7878

## Security

- Data, user accounts and the log are encrypted on disk with XChaCha20-Poly1305;
  the key comes from `QUILL_KEY` through Argon2id. Lose it and the data is gone.
- TLS 1.3 only; clients verify the server certificate.
- Salted PBKDF2-HMAC-SHA256 password hashes (600,000 rounds).
- Roles: `read`, `write`, `admin`, enforced inside the Rust engine.
- Parameters are never parsed as commands.
- Limits on connections, login attempts, request size, result size and data size.
- No `unsafe` in this project's Rust; encryption uses the RustCrypto crates.

## Limits

- Someone who can write to `data/` can swap in an older copy of the file. The
  file alone cannot show this, because the old copy is genuine. Keep an
  `anchor()` somewhere they cannot reach and open with `connect_checked`: it
  refuses a file that is older than the anchor, cut short, or a different
  database. It only protects against what happened before your newest saved
  anchor. Other changes to the file are refused.
- Data and keys are not protected from an administrator of the running machine.
- The TLS key in `certs/` is protected by file permissions only.
- Data lives on disk and can be far larger than memory. Only recently read
  blocks are cached (256 MiB by default, `QUILL_CACHE_MB` changes it), so reads
  of data not in the cache are slower than cached reads. Recent writes also wait
  in memory (up to about 64 MiB of them) before being merged to disk. The disk engine is new
  and has had less testing than the rest. Writes go one at a time (reads run in parallel, but wait while a write is
  being saved). One program opens a file at a time; to share it between
  programs or machines, run the server.
- A `quill` command-line shell; rollback checks in every wrapper; wrappers for Python, PHP, Go, Java and Node.js; raw-key support for KMS/HSM keys; simulated crash, disk-failure and corrupted-file tests; and a written [threat model](docs/THREAT_MODEL.md).
- Decimal (`real`) numbers, indexes over several columns, `SHOW COLUMNS` and `SHOW INDEXES`, and `quill_export.py` to leave for SQLite or CSV whenever you like.
- Coming from SQLite? `python quill_import.py old.sqlite new.quill` copies tables, data and indexes (see "Moving from SQLite" in the usage guide for what converts).
- No joins or replication. Join in your own code with indexed lookups inside
  a transaction; for a standby, take regular `backup`s to another machine. Batches are all-or-nothing, and Rust code can also
  read, decide and write in one transaction (`db.transaction`).
- File permissions are set on Linux and macOS; on Windows, restrict the folder yourself.
- Not independently audited. Do not expose it directly to the internet.
- Back up while running with `backup`, or close Quill and copy the `.quill`
  file. Add a recovery key with `mix quill.recovery` so a lost passphrase is not permanent data loss. Change the passphrase with `Db::change_passphrase` (instant) or `mix quill.rekey` or `Db::rekey` (see the
  usage guide).

## What Quill is

An encrypted, injection-resistant, zero-config embedded data store. It is not a
general-purpose relational engine: there are no joins or subqueries, one writer
at a time, and rollback detection needs an external anchor. It is not yet
independently audited. See `docs/THREAT_MODEL.md`.

Updates never invalidate your database: see [compatibility](docs/COMPATIBILITY.md).

## Licence

Public domain, under [The Unlicense](LICENSE). Use it for anything.
