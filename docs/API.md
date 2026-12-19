# Quill API

Values map as follows:

| Quill | Elixir | JSON |
|---|---|---|
| int | integer (64-bit) | number without a fraction |
| real | float (never NaN or infinite) | number with a fraction |
| text | `String.t()` | string |
| `yes` / `no` | `true` / `false` | `true` / `false` |
| `nothing` | `nil` | `null` |

Send every value as a `?` parameter. Table and column names cannot be
parameters, so take them from a fixed list in your code, never from user input.

## Python, PHP, Go, Java, Node.js and C

Every wrapper has the same shape: `connect(path, key)`, then `execute(command,
params)` (rows for queries, the new id for `put`, a count for other writes),
`executemany` / `executeMany` (up to 1,000,000 rows, only `put`, `change` or
`remove`, one transaction), `backup(to)` and `close()`. Errors are exceptions
(`QuillError` in PHP, `error` returns in Go). Value types are null, boolean,
integer, float and string.

| Language | Entry point |
|---|---|
| Python | `bindings/python/quill.py`: `quill.connect(path, key)` |
| PHP | `bindings/php/Quill.php`: `Quill::connect($path, $key)`, `->execute()`, `->executeMany()` (`composer require cryotap/quilldb`, then `vendor/bin/quill-install` for the library) |
| Go | `bindings/go`: `quill.Connect(path, key)`, `Query`, `Execute`, `ExecuteMany` |
| Java 22+ | `bindings/java/Quill.java`: `Quill.connect(path, key)`, `query`, `execute`, `executeMany` |
| Node.js | `bindings/node/quill.js`: `connect(path, key)` (`npm install @cryotap/quilldb`; the package carries the library for Linux x64, macOS arm64 and Windows x64) |

The C contract, including the data format, is in [quill.h](../ffi/include/quill.h).
Setup notes for each language are in the usage guide. Rollback
checking: `db.anchor()` returns a text to store off the machine, and
connecting with it (`anchor=` in Python, `Quill::connect($p, $k, $anchor)` in PHP,
`ConnectChecked` in Go, a third argument in Java and Node) refuses a rolled-back,
truncated or swapped file. In C: `quill_anchor` and `quill_open_checked`.

## Moving data in and out

`python bindings/python/quill_import.py old.sqlite new.quill` (or `--csv file.csv`)
imports; `quill_export.py app.quill out.sqlite` (or `--csv app.quill folder`)
exports. Both read the passphrase from `QUILL_KEY`. See the usage guide for
what converts.

## Rust (no server, no Elixir)

    quill_core = { git = "https://github.com/Cryotap/Quilldb" }

| Function | Does |
|---|---|
| `Db::connect(path, passphrase)` | Open or create a database |
| `db.exec(command, params)` | Run one command with full rights |
| `db.backup(path)` | Copy to a new encrypted file while open |
| `db.run(command, params, role)` | Run with a chosen role |
| `db.batch(&[(command, params)], role, false)` | All-or-nothing batch |
| `db.transaction(role, \|tx\| { ... })` | Read, decide in code, then write; `tx.run(command, params)`. Saved together, or discarded if the closure returns an error |
| `db.exec_many(command, rows)` | Run one `put` per row of parameters, as one transaction |
| `db.anchor()` / `Db::connect_checked(path, passphrase, anchor)` | A marker to store elsewhere, and opening that refuses files older than it |
| `db.stats()` | File size, live data, sorted files, pending changes, tables, cache hits and misses |
| `SHOW INDEXES FROM t` | Command: one row per index, with its columns (comma-separated, in order) and whether it is unique |
| `SHOW COLUMNS FROM t` | Command: name, type, indexed, unique for every column (including `id`) |
| `Db::add_recovery_key(path, passphrase)` | Adds a random recovery key (returned once) that opens the database like a passphrase; up to 8 keys |
| `Db::change_passphrase(path, old, new)` | Instantly swap a passphrase or recovery key, no data rewritten (closed database) |
| `Db::revoke_key(path, passphrase, secret)` | Remove a passphrase or recovery key |
| `Db::add_raw_key(path, passphrase, &key)` | Lets a raw 32-byte key (from your key service or hardware module) open the database too |
| `Db::connect_raw(path, &key)` | Open with that raw key, no passphrase |
| `Db::rekey(path, old, new)` | Change the passphrase of a closed database and its `.users` file |

`params` are built with `.into()` from `&str`, `String`, `i32`, `i64`, `f64` or `bool`;
use `Value::Nothing` for no value. `make` fails if the table already exists.

Commands can be written with SQLite-style words (`SELECT`, `INSERT INTO`,
`UPDATE ... SET`, `DELETE FROM`, `CREATE TABLE`) or the short originals (`find`,
`put`, `change`, `remove`, `make`). The usage guide has the full table. Values
are always `?` parameters.

## Embedded (no server)

Add the dependency:

    {:quill, git: "https://github.com/Cryotap/Quilldb"}

Then:

    {:ok, db} = Quill.open("app.quill", passphrase)
    {:ok, {:done, 0}} = Quill.run(db, "make users (name text, age int)")
    {:ok, {:added, id}} = Quill.run(db, "put users name = ?, age = ?", ["Ann", 31])

    {:ok, {:rows, ["name"], [["Ann"]]}} =
      Quill.run(db, "find users show name when age > ?", [18])

### `Quill.open(path, passphrase)`

Returns `{:ok, db}` or `{:error, message}`. Creates the database file if it is new.
Only one open handle per database, across all programs. Share it between processes.

### `Quill.run(db, command, params \\ [], role \\ :admin)`

Returns `{:ok, {:done, count}}`, `{:ok, {:rows, columns, rows}}` or
`{:error, message}`. `role` is `:read`, `:write` or `:admin`. The default is
`:admin`, so pass a lower role when acting for a less trusted user.

### `Quill.change_passphrase/3`, `Quill.add_recovery_key/2`, `Quill.revoke_key/3`

On a closed database: `change_passphrase(path, old, new)` and
`revoke_key(path, passphrase, secret)` return `:ok` or `{:error, message}`;
`add_recovery_key(path, passphrase)` returns `{:ok, "quill-recovery-..."}`.
`mix quill.recovery` prints a recovery key for `data/app.quill`.

### `Quill.backup(db, path)` and `Quill.rekey(path, old, new)`

`backup` copies the open database to a new encrypted file and never overwrites
one. `rekey` changes the passphrase of a closed database and its users file
(`QUILL_KEY=old QUILL_NEW_KEY=new mix quill.rekey` does the same for `data/app.quill`).
Returns `:ok` or `{:error, message}`.

## Transactions

    {:ok, results} =
      Quill.batch(db, [
        {"change accounts to balance = ? when id = ?", [50, 1]},
        {"change accounts to balance = ? when id = ?", [150, 2]}
      ])

Every change is saved, or none. Later commands see earlier ones. Only `find`,
`tables`, `put`, `change` and `remove` are allowed. Over the network use
`Quill.Client.batch(conn, commands)`. A `change` that matches no rows is not an
error. You cannot make decisions between commands of a batch.

## Network client (Elixir)

    {:ok, conn} = Quill.Client.connect("127.0.0.1", 7878, "alice", password, "certs/ca.pem")

    {:ok, %{"ok" => true, "rows" => rows}} =
      Quill.Client.query(conn, "find users when name = ?", [name])

    Quill.Client.close(conn)

| Function | Returns |
|---|---|
| `connect(host, port, user, password, cacertfile)` | `{:ok, conn}` or `{:error, reason}` |
| `query(conn, command, params \\ [])` | `{:ok, reply}` or `{:error, reason}` |
| `typed(conn, command)` | Same, allowing written values. For typed input only |
| `close(conn)` | `:ok` |

A command that fails still returns `{:ok, %{"ok" => false, "error" => message}}`,
so check `"ok"`. Use each connection from one process at a time.

## Starting a server from code

    {:ok, server} =
      Quill.Server.start_link(
        path: "data/app.quill",
        passphrase: passphrase,
        certfile: "certs/server.pem",
        keyfile: "certs/server.key",
        listen: [{{127, 0, 0, 1}, 7878}]
      )

Run one server per Elixir node.

## Wire protocol (any language)

1. Connect with TLS 1.3 and verify the server against `ca.pem`.
2. Every message, both ways, is a 4-byte big-endian length followed by that many
   bytes of UTF-8 JSON.
3. Log in within 5 seconds. This message must be 4 KiB or less.
4. Send one request, read one reply, repeat.

Login:

    -> {"user": "alice", "password": "..."}
    <- {"ok": true}

A refused login gets `{"ok": false, "error": "login refused"}` and is closed.

Request (`p` is required, even when empty):

    -> {"q": "find users when age > ?", "p": [18]}

Replies:

    <- {"ok": true, "columns": ["id", "name", "age"], "rows": [[1, "Ann", 31]]}
    <- {"ok": true, "id": 1}          (after put)
    <- {"ok": true, "count": 3}       (after change or remove)
    <- {"ok": false, "error": "no such table"}

A transaction:

    -> {"batch": [{"q": "put t name = ?", "p": ["Ann"]}]}
    <- {"ok": true, "results": [{"ok": true, "id": 1}]}

Add `"typed": true` only for commands a person typed, to allow written values.
