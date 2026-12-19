"""Copy a SQLite database (or CSV files) into a Quill database.

    python quill_import.py old.sqlite new.quill            # key from QUILL_KEY
    python quill_import.py --csv people.csv new.quill      # table named "people"

Needs only Python's built-in sqlite3 and csv modules. The source is opened
read-only and never changed. Quill stores whole numbers, decimals (real), text and true/false,
so other column types are converted and each conversion is reported:
NUMERIC/DATE and other types become text, BLOB becomes hexadecimal text. A column
named id is renamed old_id, because Quill gives every row its own id.
"""
import csv
import os
import re
import sqlite3
import sys

import quill

_NAME = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*$")
BATCH = 5000


def _kind(declared):
    d = (declared or "").upper()
    if "INT" in d:
        return "int", None
    if "BOOL" in d:
        return "bool", None
    if "REAL" in d or "FLOA" in d or "DOUB" in d:
        return "real", None
    if "CHAR" in d or "CLOB" in d or "TEXT" in d or d == "":
        return "text", None
    if "BLOB" in d:
        return "text", "BLOB stored as hexadecimal text"
    return "text", "%s stored as text" % d


def _convert(value, kind):
    if value is None:
        return None
    if isinstance(value, bytes):
        return value.hex()
    if kind == "text" and not isinstance(value, str):
        return str(value)
    if kind == "real":
        n = float(value)
        if n != n or n in (float("inf"), float("-inf")):
            return None
        return n
    if kind == "int" and not isinstance(value, int):
        return None if value == "" else int(float(value))
    if kind == "bool":
        return bool(value)
    return value


def _check(name, what):
    if not _NAME.match(name):
        raise ValueError("%s %r is not a plain name (letters, digits, _); rename it first" % (what, name))


def _copy(db, table, columns, rows, notes, report):
    names = [c for c, _ in columns]
    kinds = [k for _, k in columns]
    db.execute("make %s (%s)" % (table, ", ".join("%s %s" % c for c in columns)))
    insert = "INSERT INTO %s (%s) VALUES (%s)" % (table, ", ".join(names), ", ".join("?" * len(names)))
    total, chunk = 0, []
    for row in rows:
        chunk.append([_convert(v, k) for v, k in zip(row, kinds)])
        if len(chunk) >= BATCH:
            db.executemany(insert, chunk)
            total += len(chunk)
            chunk = []
    if chunk:
        db.executemany(insert, chunk)
        total += len(chunk)
    report.append("%s: %d rows" % (table, total))
    report.extend("  note: %s.%s" % (table, n) for n in notes)
    return total


def from_sqlite(source, target, key):
    """Returns a list of report lines. Raises on names Quill cannot hold."""
    src = sqlite3.connect("file:%s?mode=ro" % os.path.abspath(source), uri=True)
    report = []
    with quill.connect(target, key) as db:
        tables = [r[0] for r in src.execute(
            "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")]
        for table in tables:
            _check(table, "table")
            info = src.execute('PRAGMA table_info("%s")' % table).fetchall()
            columns, notes = [], []
            for _, name, declared, *_ in info:
                _check(name, "column")
                kind, note = _kind(declared)
                if name.lower() == "id":  # Quill numbers every row itself as `id`
                    name = "old_id"
                    notes.append("id: renamed old_id (Quill's own id column is separate)")
                columns.append((name, kind))
                if note:
                    notes.append("%s: %s" % (name, note))
            cols = ", ".join('"%s"' % (r[1]) for r in info)
            cursor = src.execute('SELECT %s FROM "%s"' % (cols, table))
            _copy(db, table, columns, cursor, notes, report)
            for name, unique in [(r[1], r[2]) for r in src.execute('PRAGMA index_list("%s")' % table)]:
                if name.startswith("sqlite_autoindex"):
                    continue
                fields = [("old_id" if r[2].lower() == "id" else r[2])
                          for r in src.execute('PRAGMA index_info("%s")' % name)]
                if not fields or len(fields) > 8:
                    report.append("  skipped index %s (Quill allows 1 to 8 columns)" % name)
                    continue
                joined = ", ".join(fields)
                db.execute("CREATE %sINDEX ON %s (%s)" % ("UNIQUE " if unique else "", table, joined))
                report.append("  index on %s (%s)%s" % (table, joined, " (unique)" if unique else ""))
        for kind, name in src.execute(
                "SELECT type, name FROM sqlite_master WHERE type IN ('view','trigger')"):
            report.append("not copied: %s %s (Quill has none)" % (kind, name))
    src.close()
    return report


def from_csv(source, target, key, table=None):
    table = table or re.sub(r"\W", "_", os.path.splitext(os.path.basename(source))[0])
    _check(table, "table")
    report = []
    with open(source, newline="", encoding="utf-8-sig") as f, quill.connect(target, key) as db:
        reader = csv.reader(f)
        header = next(reader)
        for h in header:
            _check(h, "column")
        _copy(db, table, [(h, "text") for h in header],
              ([None if v == "" else v for v in row] for row in reader),
              ["every column is text; empty cells become null"], report)
    return report


def main(argv):
    args = argv[1:]
    csv_mode = "--csv" in args
    args = [a for a in args if a != "--csv"]
    if len(args) != 2 or not os.environ.get("QUILL_KEY"):
        print(__doc__ + "\nSet QUILL_KEY to the new database's passphrase (16+ characters).")
        return 2
    run = from_csv if csv_mode else from_sqlite
    for line in run(args[0], args[1], os.environ["QUILL_KEY"]):
        print(line)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
