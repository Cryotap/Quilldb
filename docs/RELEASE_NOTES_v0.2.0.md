# Quill v0.2.0

Quill is an encrypted, injection-resistant, zero-config embedded data store.
It is still new and **has not been independently audited**. This release is
small and safe to upgrade to from v0.1.0.

## What's new

- **Multi-column indexes.** `CREATE [UNIQUE] INDEX ON orders (customer, day)`,
  or the short form `index orders customer day` / `unique orders customer day`.
  Up to 8 columns. Searches that fix the leading columns with `=` use the
  index, and a `unique` one stops the same combination repeating (a row with
  `nothing` in any indexed column never clashes).
- **`SHOW INDEXES FROM table`** lists each index's columns and whether it is
  unique.
- **Moving data.** `quill_import.py` now recreates multi-column indexes from
  SQLite instead of skipping them, and `quill_export.py` writes them back.
- **Public domain.** Quill is released under [The Unlicense](../LICENSE).

## Fixes

- **Node.js wrapper:** reading query results ran out of memory because the
  reply parser lost its place. Fixed. The Node wrapper now passes its tests in
  CI on Linux, macOS and Windows.

## Upgrading

Files made by v0.1.0 open as before. Once v0.2.0 saves a change to a file,
**v0.1.0 can no longer open it**, because the table list is stored in a newer
layout. If you may need to go back, take a `backup` first. Nothing else about
the file format changed.

## Still true

No joins or subqueries, one writer at a time, rollback detection needs an
anchor you keep elsewhere, and bulk inserts are about level with SQLite (not
faster). See `docs/THREAT_MODEL.md` and the usage guide for limits.
