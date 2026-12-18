# Quill v0.1.0

An encrypted, injection-resistant, zero-config embedded data store, written in
Rust, with optional Elixir (Rustler) bindings and a TLS network server. First
public release. **It is new software and has not been independently audited.**

## What you get

- **One encrypted file.** Everything (data, table names, indexes) is sealed with
  XChaCha20-Poly1305 under a random data key. Passphrases go through Argon2id.
  Recovery keys, instant passphrase change, and raw keys from your own key
  service or hardware module are supported.
- **Injection-resistant by design.** Values go in as `?` parameters; the safe
  entry points refuse values written into the command text.
- **Familiar words.** `SELECT`, `INSERT INTO`, `UPDATE`, `DELETE FROM`,
  `CREATE TABLE`, `CREATE INDEX`, `ORDER BY`, `LIMIT`, plus short originals.
  Types: whole numbers, decimals (`real`), text, true/false.
- **Bigger than memory.** Our own log-structured disk engine, with a block
  cache and Bloom filters.
- **Transactions, indexes (unique too), hot backup, rollback detection with an
  anchor, schema changes.**
- **Wrappers** for Python, PHP, Go and Java 22+ (tested in CI on Linux, Windows
  and macOS) and Node.js (written, **untested**), all over a small C interface.
- **Moving in and out:** `quill_import.py` (SQLite, CSV) and `quill_export.py`
  (SQLite, CSV), so nobody is locked in.
- **Tests:** unit and model tests, 100 random process kills, simulated disk
  failures at ~240 points, 120 corrupted-file cases, run on every change.

## Speed (GitHub Actions runners; they are noisy and shared)

Against SQLite (default settings, same machine, same run), Quill is:

- **Single durable inserts:** about 2.3 to 2.8 times faster on Linux, 1.1 to 1.3
  times on Windows and macOS. (Both are limited by the disk's sync speed.)
- **Indexed lookups:** about 2.4 to 3.5 times faster in Rust on Linux; 1.0 to
  1.7 times from Python and on Windows and macOS.
- **Bulk inserts in batches:** about level with SQLite (roughly 0.7 to 1.3 times,
  changing from run to run). Quill encrypts every write; SQLite does not.

Your numbers will differ. `bench/` and `bindings/python/bench.py` reproduce them.

## What it is not

- **Not a relational engine:** no joins, subqueries or expressions. You join in
  application code, inside a transaction.
- **One writer at a time.** Readers run in parallel but wait while a write is saved.
- **One process opens a file** at a time. No built-in replication; keep a standby
  by copying `backup` files.
- **Rollback to an old copy is only detected** if you keep an anchor
  (`Db::anchor`, `Db::connect_checked`), and only in the Rust API so far.
- **A lost passphrase means lost data** unless you added a recovery key. Add one.
- **Not independently audited**, and the disk engine is new. See
  `docs/THREAT_MODEL.md` for exactly what is claimed.
- Crash and disk-failure tests are simulated, not a power cut on real hardware.
- The Elixir layer and network server are covered by CI but have had the least
  real-world use.

## Getting started

See the README and `docs/USAGE.md`. Libraries for Linux, Windows and macOS and a
`quill-bindings.zip` with all the wrappers are attached to this release, with
`SHA256SUMS.txt`.
