"""Quill (encrypted) against Python's built-in sqlite3 (not encrypted)."""
import os
import shutil
import sqlite3
import time

import quill

SINGLE, BULK, LOOKUPS = 1000, 100_000, 100_000


def timed(name, count, work):
    start = time.perf_counter()
    work()
    print(f"  {name:<26}{count / (time.perf_counter() - start):>12,.0f} per second")


def bench(label, put_one, put_many, find):
    text = "x" * 64
    print(label)
    timed("single durable inserts", SINGLE, lambda: [put_one((i, text)) for i in range(SINGLE)])
    rows = [(i, text) for i in range(SINGLE, SINGLE + BULK)]
    timed("bulk inserts", BULK, lambda: [put_many(rows[i : i + 10_000]) for i in range(0, BULK, 10_000)])
    timed("indexed lookups", LOOKUPS, lambda: [find(i) for i in range(LOOKUPS)])


# A folder on a real disk, so syncing costs what it normally would.
shutil.rmtree("bench-data", ignore_errors=True)
os.makedirs("bench-data")

db = quill.connect("bench-data/quill", "benchmark passphrase only")
db.execute("make t (k int, v text)")
db.execute("index t k")
put = "put t k = ?, v = ?"
bench(
    "Quill (compiled module)" if quill._fast else "Quill (pure Python)",
    lambda row: db.execute(put, row),
    lambda rows: db.executemany(put, rows),
    lambda i: db.execute("find t when k = ?", (i,)),
)
db.close()

lite = sqlite3.connect("bench-data/sqlite.db")
lite.executescript(
    "PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;"
    "PRAGMA fullfsync=ON; PRAGMA checkpoint_fullfsync=ON;"
    "CREATE TABLE t (id INTEGER PRIMARY KEY, k INTEGER, v TEXT); CREATE INDEX t_k ON t (k);"
)
insert = "INSERT INTO t (k, v) VALUES (?, ?)"


def one(row):
    with lite:
        lite.execute(insert, row)


def many(rows):
    with lite:
        lite.executemany(insert, rows)


bench("SQLite", one, many, lambda i: lite.execute("SELECT id, k, v FROM t WHERE k = ?", (i,)).fetchall())
lite.close()
shutil.rmtree("bench-data")
