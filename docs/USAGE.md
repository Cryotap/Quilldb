# Using Quill

## 1. Install

You need Rust 1.89+, Elixir 1.18+, Erlang/OTP 27 and the `openssl` command.

    git clone https://github.com/Cryotap/quilldb
    cd quilldb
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

| Command | Does | Role |
|---|---|---|
| `tables` | List tables | read |
| `find T [show a, b] [when C] [sort a [down]] [take N]` | Read rows | read |
| `put T a = V, b = V` | Add one row | write |
| `change T to a = V when C` | Update matching rows | write |
| `change T to a = V everything` | Update all rows | write |
| `remove T when C` | Delete matching rows | write |
| `remove T everything` | Delete all rows | write |
| `make T (a int, b text, c bool)` | Create a table | admin |
| `scrap T` | Delete a table | admin |
| `index T column` | Speed up `=`, `<`, `>` searches | admin |
| `unique T column` | Index that also forbids repeated values | admin |
| `tidy` | Compact the log | admin |

**Names** start with a letter or `_`, use letters, digits and `_`, are up to 64
characters, and ignore case.

**Values** are whole numbers (64-bit), `"text"` (escapes `\"`, `\\`, `\n`),
`yes`, `no` and `nothing`. A column you leave out of `put` is `nothing`.

**Every row has an `id`**, numbered from 1 and never reused. You cannot set it.
`put` reports how many rows it added, not the new id.

**Conditions** compare a column with a value using `=`, `!=`, `<`, `<=`, `>`,
`>=` or `has` (text contains, case sensitive). Combine them with `not`, `and`,
`or` (applied in that order) and brackets. `<`, `>` and friends never match
`nothing`; use `= nothing` or `!= nothing`.

## Indexes

`unique users name` stops two rows sharing a name (`nothing` may repeat).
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

## Backups

Stop the server and copy the whole `data/` folder. Keep `QUILL_KEY` somewhere
separate. To restore, put the folder back.

## Limits

| Item | Limit |
|---|---|
| Command | 16 KiB |
| One text value | 64 KiB |
| Parameters per command | 64 |
| Columns per table / tables | 64 / 256 |
| Indexes per table / commands per batch | 8 / 1000 |
| One result | 10,000 rows or 4 MiB |
| All data | 256 MiB, held in memory |
| Network request | 128 KiB |
| Connections | 200 total, 20 per address |
| Failed logins | 5 per address per minute |
| Idle connection | closed after 5 minutes |

## Common errors

| Message | What to do |
|---|---|
| `values must be passed as ? parameters` | Send values separately (see [API](API.md)) |
| `add 'when <condition>' or 'everything'` | Say which rows to change or remove |
| `permission denied` | Use an account with the right role |
| `login refused` | Check name and password; wait a minute after repeated failures |
| `wrong encryption passphrase` | Set the `QUILL_KEY` the database was created with |
| `database is already open elsewhere` | Stop the other program using `data/` |
| `database file is corrupt` | Restore from a backup |
| `too many rows` / `result too large` | Add `take`, or `show` fewer columns |
