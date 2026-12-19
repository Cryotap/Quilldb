# Using Quill

## 1. Install

You need Rust 1.89+, Elixir 1.18+, Erlang/OTP 27 and the `openssl` command.

    git clone https://github.com/Cryotap/Quilldb
    cd Quilldb
    mix deps.get
    mix compile

## 2. Set up

The commands below are for Linux and macOS shells.

    mix quill.certs
    export QUILL_KEY='replace with a long random passphrase'
    export QUILL_PASSWORD='replace with a long password'
    mix quill.user add alice admin

- `QUILL_KEY` encrypts the database (16 bytes or more). **If you lose it, the data cannot be recovered.**
- `QUILL_PASSWORD` is the account password (12 to 1024 bytes).
- User names use `a-z`, `0-9` and `_`, up to 32 characters.

## 3. Start the server and connect

    mix quill.serve                 # needs QUILL_KEY

In a second terminal:

    export QUILL_PASSWORD='the password for alice'
    mix quill.shell alice           # type quit to leave

## 4. Your first table

    make users (name text, age int, active bool)
    put users name = "Ann", age = 31, active = yes
    put users name = "Bob", age = 17
    find users
    find users show name when age >= 18
    change users to age = 32 when id = 1
    remove users when name = "Bob"

## The language

Quill uses words that SQLite users already know. The older short words (`make`,
`put`, `find`, `when`, ...) still work and mean the same.

| Familiar form | Short form | Role |
|---|---|---|
| `SELECT a, b FROM T [WHERE C] [ORDER BY a [DESC]] [LIMIT N [OFFSET M]]` (or `SELECT *`) | `find T [show a, b] [when C] [sort a [down]] [skip M] [take N]` | read |
| `SELECT COUNT(*) FROM T [WHERE C]` | `count T [when C]` | read |
| `SELECT SUM(a) FROM T [WHERE C]` | `total T a [when C]` | read |
| `SELECT MIN(a)` / `MAX(a) FROM T [WHERE C]` | `lowest T a` / `highest T a` | read |
| `SHOW TABLES` | `tables` | read |
| `INSERT INTO T (a, b) VALUES (?, ?)` | `put T a = ?, b = ?` | write |
| `UPDATE T SET a = ? WHERE C` | `change T to a = ? when C` | write |
| `DELETE FROM T WHERE C` | `remove T when C` | write |
| `CREATE TABLE T (a INTEGER, b TEXT, c BOOLEAN)` | `make T (a int, b text, c bool)` | admin |
| `DROP TABLE T` | `scrap T` | admin |
| `CREATE [UNIQUE] INDEX [name] ON T (a[, b ...])` | `index T a [b ...]` / `unique T a [b ...]` | admin |
| `ALTER TABLE T ADD [COLUMN] a type` | `grow T a type` | admin |
| `VACUUM` | `tidy` | admin |

This is not SQL. It looks familiar so moving is easy, but there are no joins,
subqueries, expressions or `*` in `INSERT`. `UPDATE` and `DELETE` must say
`WHERE <condition>`, or `WHERE all` to mean every row, so a slip cannot wipe a
table. Write `null`, `true` and `false` or the older `nothing`, `yes`, `no`;
`<>` means `!=`; `a IS NULL` and `a IS NOT NULL` work. Values must still be
`?` parameters, which is what blocks injection. Programs you type into by hand
(the shell) may also write values such as `'it''s'` or `"text"`.

The rest of this guide uses the short forms. The table below lists them.

| Command | Does | Role |
|---|---|---|
| `tables` | List tables | read |
| `find T [show a, b] [when C] [sort a [down]] [skip N] [take N]` | Read rows | read |
| `count T [when C]` | Count rows | read |
| `total T a [when C]` | Add up an int column | read |
| `lowest T a [when C]`, `highest T a [when C]` | Smallest or largest value | read |
| `grow T a type` | Add a column; old rows get `nothing` | admin |
| `put T a = V, b = V` | Add one row and return its `id` | write |
| `change T to a = V when C` | Update matching rows | write |
| `change T to a = V everything` | Update all rows | write |
| `remove T when C` | Delete matching rows | write |
| `remove T everything` | Delete all rows | write |
| `make T (a int, b text, c bool)` | Create a table | admin |
| `scrap T` | Delete a table | admin |
| `index T column [column ...]` | Speed up `=`, `<`, `>` searches (several columns: `=` on the leading ones) | admin |
| `unique T column [column ...]` | Index that also forbids repeated values (or combinations) | admin |
| `tidy` | Rewrite the file, dropping dead data | admin |

**Names** start with a letter or `_`, use letters, digits and `_`, are up to 64
characters, and ignore case.

**Values** are whole numbers (64-bit), decimals like `2.5`, `"text"` (escapes `\"`, `\\`, `\n`),
`yes`, `no` and `nothing`. A column you leave out of `put` is `nothing`.

**Every row has an `id`**, numbered from 1 and never reused. You cannot set it.
`put` returns the new id.

**Conditions** compare a column with a value using `=`, `!=`, `<`, `<=`, `>`,
`>=` or `has` (text contains, case sensitive). Combine them with `not`, `and`,
`or` (applied in that order) and brackets. `<`, `>` and friends never match
`nothing`; use `= nothing` or `!= nothing`.

## Indexes

`unique users name` stops two rows sharing a name (`nothing` may repeat).

An index can cover several columns, up to 8: `index orders customer day` or
`CREATE [UNIQUE] INDEX ON orders (customer, day)`. It serves searches that fix
its first columns with `=` (`find orders when customer = ? and day = ?`, or
just `customer = ?`), and a `unique` one stops the same combination repeating
(a row with `nothing` in any of the columns never clashes). Put the column you
search most on its own first. `SHOW INDEXES FROM t` lists them.

Indexes use extra memory and can only be removed by `scrap`ping the table.

## Other computers

    mix quill.certs 192.168.1.10          # the server's address
    mix quill.serve --listen 192.168.1.10:7878

Copy **only `certs/ca.pem`** to each client, then:

    mix quill.shell alice 192.168.1.10 7878

Running `quill.certs` again replaces the certificates, so restart the server and
copy the new `ca.pem`. Certificates expire after 825 days. Do not expose the
server directly to the internet.

## Users

    mix quill.user add bob read       # also changes an existing user's role and password
    mix quill.user remove bob

Both need `QUILL_KEY`; `add` also needs `QUILL_PASSWORD`. Changes end that
user's open sessions at their next request.

## The database file

Each database is one encrypted file, such as `app.quill`. The server and
`mix` tasks use `data/app.quill`. Next to it you may see:

- `app.quill.lock`: stops two programs opening it at once
- `app.quill.users`: server accounts, encrypted
- `app.quill.new`: temporary, while running `tidy`

## Backups

While Quill is running, call `backup` from your code (`db.backup("copy.quill")`
in Python or Rust, `Quill.backup(db, "copy.quill")` in Elixir). It makes one
encrypted file that opens with the same key, and never overwrites a file. It is
not available over the network.

Otherwise close Quill and copy `app.quill`. For server accounts, also copy
`app.quill.users`.
Keep `QUILL_KEY` somewhere separate.

## Detecting rollback

Someone with write access to the folder can put back an older, genuine copy of
`app.quill`, and nothing inside the file can say it is old. Quill therefore
gives you a marker to keep elsewhere:

```rust
let anchor = db.anchor()?;           // e.g. "q1-3fa9...-1204"; store it off this machine
// later:
let db = Db::connect_checked(path, passphrase, &anchor)?;  // refuses older or different files
```

Store a new anchor regularly (after each backup, say). An anchor survives
`tidy`, `rekey` and restarts. Opening a restored backup with a newer anchor is
refused on purpose; open it with plain `connect` once you mean to roll back.
In Elixir, `Quill.anchor(db)` returns the same text. The other languages have
it too: `db.anchor()` and then `connect(path, key, anchor=...)` in Python,
`Quill::connect($path, $key, $anchor)` in PHP, `ConnectChecked` in Go,
`Quill.connect(path, key, anchor)` in Java, `connect(path, key, anchor)` in
Node. Checking on open from Elixir and the server is not wired up yet.

## What Quill is for

Quill suits local apps and internal tools. One program has a database open at
a time. Many threads can read at once; writes are saved one at a time, and
readers wait while a write is saved. For several programs or machines, run the
server, which holds the database and takes network clients. Quill has no
replication and no joins. Join in code, using indexed lookups inside a
transaction, and keep a standby by sending `backup` files to another machine.

## Moving from SQLite (or a CSV file)

The Python package includes an importer that needs nothing else:

```
export QUILL_KEY='a new passphrase, 16+ characters'
python quill_import.py old.sqlite new.quill        # every table, with its data and indexes
python quill_import.py --csv people.csv new.quill  # one table, named after the file
```

or from code: `quill_import.from_sqlite("old.sqlite", "new.quill", key)`. Your
SQLite file is opened read-only and never changed. The importer prints what it
did, including everything it could not carry over exactly:

- Quill stores whole numbers, decimals (`real`), text and true/false. REAL and
  FLOAT columns stay decimals; NUMERIC, DATE and other types become text, and
  BLOBs become hexadecimal text.
- A column named `id` is renamed `old_id`, because Quill numbers every row itself.
- Indexes (single or multi-column, and UNIQUE ones) are recreated. Views and
  triggers are listed but not copied.
- Names must be plain letters, digits and `_`.

Your queries mostly carry over (`SELECT`, `INSERT`, `UPDATE`, `DELETE`,
`WHERE`, `ORDER BY`, `LIMIT`), but there are no joins, subqueries or
expressions, so check the list above before you commit to moving.

## The command-line shell

```
QUILL_KEY='your passphrase' quill app.quill                       # interactive
QUILL_KEY='your passphrase' quill app.quill -c "SELECT * FROM users"
```

It is in each system's download (and `cargo build --release --bin quill` in
`core/`). Dot-commands: `.tables`, `.columns TABLE`, `.anchor`, `.backup PATH`,
`.quit`. The passphrase comes only from `QUILL_KEY`, never the command line.
Typed lines may contain written values (`'text'`, `42`, `2.5`), so use it for
looking around and by hand, not to run lines built from other people's input.

## Packaging

Each wrapper has the metadata a package registry needs (`composer.json` in the
repository root for PHP, `package.json` for Node, `pom.xml` for Java, `setup.py` and
`pyproject.toml` for Python under the name `quilldb`; the Go module path is
`github.com/Cryotap/Quilldb/bindings/go`). None is published yet. Until they
are, copy the wrapper next to the library as described above. The wrappers do
not bundle the native library, so a registry package would still need a build
per system.

## Other languages

Quill has wrappers for Python, PHP, Go, Java and Node.js in `bindings/`, all over
the same small C interface (`ffi/include/quill.h`), and each is one file or
package that you copy next to the library. They all work the same way:
`connect(path, key)`, then `execute(command, [params])` (queries return rows,
`put` the new id, other writes a count), `executeMany`, `backup`, `close`.

| Language | File | Needs |
|---|---|---|
| Python | `bindings/python/quill.py` | nothing extra (an optional compiled module is faster) |
| PHP 7.4+ | `bindings/php/Quill.php` | the FFI extension (`ffi.enable=true` under a web server); `composer require cryotap/quilldb` then `vendor/bin/quill-install` fetches and checks the library for your system |
| Go | `bindings/go` | cgo and a C compiler |
| Java 22+ | `bindings/java/Quill.java` | `--enable-native-access=ALL-UNNAMED` |
| Node.js | `bindings/node/quill.js` | `npm install @cryotap/quilldb` (carries the library for Linux x64, macOS arm64, Windows x64; elsewhere set `QUILL_LIB`) |

Set `QUILL_LIB` to the library's path, or put it next to the wrapper.

## Keys from a key-management service or hardware module

If your own code fetches a 32-byte secret from a cloud key service or a
hardware module, `Db::add_raw_key(path, passphrase, &key)` lets that key open
the database too, and `Db::connect_raw(path, &key)` opens it with no
passphrase. The key must be random and secret. This is available in Rust only
for now.

## Leaving again: export

You are never locked in. This writes a SQLite file (tables, data and indexes)
or one CSV file per table:

```
python quill_export.py app.quill out.sqlite
python quill_export.py --csv app.quill out_folder
```

## Decimal numbers

Columns of type `real` (also `float`, `double`) hold decimal numbers. Whole
numbers written to them are stored as decimals. They sort, index and compare
numerically, negatives included, and `total` adds them. NaN and infinity are
refused. `SHOW COLUMNS FROM table` lists a table's columns and types, and whether each starts an index; `SHOW INDEXES FROM table` lists the indexes themselves.

## Losing the passphrase

Everything is encrypted under a random data key, which is kept in up to eight
key slots in the file header. Each slot is opened by its own passphrase or
recovery key. So you can protect against a lost passphrase:

```
QUILL_KEY='current passphrase' mix quill.recovery      # prints a recovery key once
```

Print it and lock it away (a safe, a password manager used by someone else).
`Db::add_recovery_key(path, passphrase)` does the same in Rust. The recovery
key opens the database anywhere a passphrase does. `Db::change_passphrase(path,
old, new)` swaps a passphrase instantly, with no data rewritten, and
`Db::revoke_key(path, passphrase, secret)` removes an old passphrase or a
recovery key. Close the database first. If you lose **every** passphrase and
recovery key, the data cannot be recovered: that is what makes it secure, so
store at least one recovery key before you rely on the database.

Edits to the slots are small and written one slot at a time, but keep a backup before
changing them. `rekey` (below) also replaces the data key itself, and clears
the other slots; add a recovery key again afterwards.

## Changing the passphrase and the data key

Stop Quill, take a backup, then run `QUILL_KEY=old QUILL_NEW_KEY=new mix quill.rekey`
(Elixir) or call `Db::rekey(path, old, new)` (Rust). It writes a new file under
a fresh key, checks that it opens, and swaps it in, together with
`app.quill.users`. If the power fails mid-swap, restore the backup.

## Transactions that read first (Rust)

```rust
db.transaction(Role::Write, |tx| {
    let Output::Rows { rows, .. } = tx.run("find acct show balance when id = ?", &[1.into()])? else { unreachable!() };
    // decide in your own code, then write
    tx.run("change acct to balance = ? when id = ?", &[new_balance.into(), 1.into()])?;
    Ok(())
})?;
```

Everything is saved together or discarded if your code returns an error. Other
writers wait while it runs, so keep it short. Network and Python access still
use `batch`.

## Monitoring (Rust)

`db.stats()` returns file size, live data, sorted files on disk, pending
changes, tables, and cache hits and misses.

## Limits

| Item | Limit |
|---|---|
| Total data | Disk space only; set `QUILL_MAX_MB` to cap it |
| One text value | 16 MiB |
| One result | 1,000,000 rows or 256 MiB |
| `executemany` / `exec_many` | 1,000,000 rows |
| Commands per batch | 100,000 |
| One network request | 32 MiB |
| Command text | 16 KiB (send data as parameters) |
| Columns per table / tables | 64 / 256 |
| Parameters per command / indexes per table | 64 / 8 |
| Connections | 200 total, 20 per address |
| Failed logins | 5 per address per minute |
| Idle connection | closed after 5 minutes |

Data is read from disk as needed. Memory is used for recent writes, a block
cache (`QUILL_CACHE_MB`, 256 by default), and a few bytes per table. A 5 million
row, 1.6 GB test used about 270 MB of RAM with a 64 MB cache. Give the cache
more room if your busy data is larger than that. The file grows as data is
written and old versions are merged away in the background; `tidy` rewrites it
at its smallest.

## Common errors

| Message | What to do |
|---|---|
| `values must be passed as ? parameters` | Send values separately (see [API](API.md)) |
| `add 'when <condition>' or 'everything'` | Say which rows to change or remove |
| `permission denied` | Use an account with the right role |
| `login refused` | Check name and password; wait a minute after repeated failures |
| `wrong encryption passphrase` | Set the `QUILL_KEY` the database was created with |
| `database is already open elsewhere` | Stop the other program using the file |
| `database file is corrupt` | Restore from a backup |
| `too many rows` / `result too large` | Add `take`, or `show` fewer columns |
