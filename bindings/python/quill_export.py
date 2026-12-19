"""Copy a Quill database out to a SQLite file or CSV files, so you are never locked in.

    python quill_export.py app.quill out.sqlite          # every table, with indexes
    python quill_export.py --csv app.quill out_folder    # one CSV per table

Set QUILL_KEY to the database passphrase. Quill's own `id` column is kept.
"""
import csv
import os
import sqlite3
import sys

import quill

PAGE = 5000
_SQLITE = {"int": "INTEGER", "text": "TEXT", "bool": "BOOLEAN", "real": "REAL"}


def _pages(db, table):
    after = 0
    while True:
        rows = db.execute("SELECT * FROM %s WHERE id > ? ORDER BY id LIMIT ?" % table, [after, PAGE])
        if not rows:
            return
        yield rows
        after = rows[-1][0]


def to_sqlite(source, target, key):
    if os.path.exists(target):
        raise FileExistsError("%s already exists" % target)
    report = []
    out = sqlite3.connect(target)
    with quill.connect(source, key) as db:
        for (table,) in db.execute("SHOW TABLES"):
            columns = db.execute("SHOW COLUMNS FROM %s" % table)
            defs = ", ".join(
                '"%s" %s%s' % (name, _SQLITE[kind], " PRIMARY KEY" if name == "id" else "")
                for name, kind, _, _ in columns)
            out.execute('CREATE TABLE "%s" (%s)' % (table, defs))
            insert = 'INSERT INTO "%s" VALUES (%s)' % (table, ",".join("?" * len(columns)))
            total = 0
            for rows in _pages(db, table):
                out.executemany(insert, rows)
                total += len(rows)
            for number, (names, unique) in enumerate(db.execute("SHOW INDEXES FROM %s" % table)):
                fields = ", ".join('"%s"' % n for n in names.split(","))
                out.execute('CREATE %sINDEX "%s_%d" ON "%s" (%s)'
                            % ("UNIQUE " if unique else "", table, number, table, fields))
            report.append("%s: %d rows" % (table, total))
    out.commit()
    out.close()
    return report


def to_csv(source, folder, key):
    os.makedirs(folder, exist_ok=True)
    report = []
    with quill.connect(source, key) as db:
        for (table,) in db.execute("SHOW TABLES"):
            names = [c[0] for c in db.execute("SHOW COLUMNS FROM %s" % table)]
            total = 0
            with open(os.path.join(folder, table + ".csv"), "x", newline="", encoding="utf-8") as f:
                writer = csv.writer(f)
                writer.writerow(names)
                for rows in _pages(db, table):
                    writer.writerows(rows)
                    total += len(rows)
            report.append("%s: %d rows" % (table, total))
    return report


def main(argv):
    args = [a for a in argv[1:] if a != "--csv"]
    if len(args) != 2 or not os.environ.get("QUILL_KEY"):
        print(__doc__ + "\nSet QUILL_KEY to the database passphrase.")
        return 2
    run = to_csv if "--csv" in argv else to_sqlite
    print("\n".join(run(args[0], args[1], os.environ["QUILL_KEY"])))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
