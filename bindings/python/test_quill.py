import os
import tempfile
import threading
import unittest

import quill

KEY = "a test passphrase, long enough"


class QuillTest(unittest.TestCase):
    def test_anchor_refuses_a_rolled_back_file(self):
        import shutil

        with tempfile.TemporaryDirectory() as folder:
            d = os.path.join(folder, "a.quill")
            with quill.connect(d, KEY) as db:
                db.execute("make t (n int)")
                db.execute("put t n = ?", [1])
            shutil.copy(d, d + ".old")
            with quill.connect(d, KEY) as db:
                db.execute("put t n = ?", [2])
                anchor = db.anchor()
            self.assertTrue(anchor.startswith("q1-"))
            with quill.connect(d, KEY, anchor=anchor) as db:
                self.assertEqual(db.execute("SELECT COUNT(*) FROM t"), [(2,)])
            shutil.copy(d + ".old", d)  # an attacker restores the older file
            with self.assertRaises(quill.Error):
                quill.connect(d, KEY, anchor=anchor)

    def test_decimals(self):
        with tempfile.TemporaryDirectory() as folder:
            with quill.connect(os.path.join(folder, "r.quill"), KEY) as db:
                db.execute("make p (name text, price real)")
                db.executemany("INSERT INTO p (name, price) VALUES (?, ?)",
                               [["a", 2.5], ["b", -1.25], ["c", 10], ["d", None]])
                db.execute("CREATE INDEX ON p (price)")
                self.assertEqual(db.execute("SELECT name FROM p ORDER BY price"),
                                 [("d",), ("b",), ("a",), ("c",)])
                self.assertEqual(db.execute("SELECT name, price FROM p WHERE price > ? ORDER BY price", [0]),
                                 [("a", 2.5), ("c", 10.0)])
                self.assertEqual(db.execute("SELECT name FROM p WHERE price < ?", [-1.0]), [("b",)])
                self.assertEqual(db.execute("SELECT SUM(price) FROM p"), [(11.25,)])
                self.assertEqual(db.execute("SELECT MAX(price) FROM p"), [(10.0,)])
                with self.assertRaises(quill.Error):
                    db.execute("INSERT INTO p (price) VALUES (?)", [float("nan")])
                with self.assertRaises(quill.Error):
                    db.execute("INSERT INTO p (price) VALUES (?)", ["x"])

    def test_round_trip(self):
        with tempfile.TemporaryDirectory() as folder:
            d = os.path.join(folder, "app.quill")
            with quill.connect(d, KEY) as db:
                db.execute("make t (name text, n int, ok bool)")
                row = ["Zoë \0 ?", -(2**63), True]
                self.assertEqual(db.execute("put t name = ?, n = ?, ok = ?", row), 1)
                self.assertEqual(db.execute("put t name = ?", [None]), 2)  # the new id
                self.assertEqual(db.execute("find t"), [(1, *row), (2, None, None, None)])
                self.assertEqual(db.executemany("put t n = ?", [[i] for i in range(500)]), 500)
                for bad in (["x"], [1.5], [2**63]):
                    with self.assertRaises(quill.Error):
                        db.executemany("put t n = ?", [[1], bad])
                with self.assertRaises(quill.Error):
                    db.execute("put t n = 1")
                self.assertEqual(len(db.execute("find t")), 502)
            with self.assertRaises(quill.Error):
                db.execute("tables")
            with self.assertRaises(quill.Error):
                quill.connect(d, "the wrong passphrase!!")
            with quill.connect(d, KEY) as again:
                self.assertEqual(again.execute("find t show n when id = ?", [3]), [(0,)])

    def test_everyday_features(self):
        with tempfile.TemporaryDirectory() as folder:
            path, copy = os.path.join(folder, "a.quill"), os.path.join(folder, "b.quill")
            with quill.connect(path, KEY) as db:
                db.execute("make t (n int)")
                db.executemany("put t n = ?", [[i] for i in range(10)])
                db.execute("grow t note text")
                self.assertEqual(db.execute("put t n = ?, note = ?", [10, "new"]), 11)
                self.assertEqual(db.execute("count t"), [(11,)])
                self.assertEqual(db.execute("total t n when n > ?", [7]), [(27,)])
                self.assertEqual(db.execute("find t show n skip ? take ?", [2, 2]), [(2,), (3,)])
                db.backup(copy)
                with self.assertRaises(quill.Error):
                    db.backup(copy)
            with quill.connect(copy, KEY) as restored:
                self.assertEqual(restored.execute("highest t n"), [(10,)])

    def test_threads_and_close(self):
        with tempfile.TemporaryDirectory() as folder:
            d = os.path.join(folder, "app.quill")
            db = quill.connect(d, KEY)
            db.execute("make t (n int)")
            db.executemany("put t n = ?", ([i] for i in range(100)))

            def work():
                try:
                    for _ in range(200):
                        db.execute("find t when n < ?", (5,))
                except quill.Error:
                    pass  # closed underneath us

            threads = [threading.Thread(target=work) for _ in range(4)]
            for t in threads:
                t.start()
            if quill._fast:  # only the compiled module allows an early close
                db.close()
            for t in threads:
                t.join()
            db.close()
            with quill.connect(d, KEY) as again:
                self.assertEqual(len(again.execute("find t")), 100)


class ImportTest(unittest.TestCase):
    def test_sqlite_and_csv(self):
        import sqlite3

        import quill_import

        with tempfile.TemporaryDirectory() as folder:
            old = os.path.join(folder, "old.sqlite")
            c = sqlite3.connect(old)
            c.execute("CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT, score REAL, ok BOOLEAN, pic BLOB)")
            c.executemany("INSERT INTO users VALUES (?,?,?,?,?)",
                          [(i, "u%d" % i, i / 2, i % 2, b"\x01\xff") for i in range(1, 12001)])
            c.execute("INSERT INTO users VALUES (99999, NULL, NULL, NULL, NULL)")
            c.execute("CREATE UNIQUE INDEX by_name ON users (name)")
            c.execute("CREATE INDEX by_pair ON users (ok, name)")
            c.execute("CREATE VIEW v AS SELECT * FROM users")
            c.commit()
            c.close()
            new = os.path.join(folder, "new.quill")
            report = quill_import.from_sqlite(old, new, KEY)
            self.assertIn("users: 12001 rows", report)
            self.assertTrue(any("not copied: view v" in r for r in report))
            with quill.connect(new, KEY) as db:
                self.assertEqual(db.execute("SELECT COUNT(*) FROM users"), [(12001,)])
                self.assertEqual(
                    db.execute("SELECT old_id, name, score, ok, pic FROM users WHERE old_id = ?", [3]),
                    [(3, "u3", 1.5, True, "01ff")])
                self.assertEqual(sorted(db.execute("SHOW INDEXES FROM users")),
                                 [("name", True), ("ok,name", False)])
                self.assertEqual(
                    db.execute("SELECT old_id FROM users WHERE ok = ? AND name = ?", [True, "u3"]),
                    [(3,)])
                with self.assertRaises(quill.Error):  # the unique index came across
                    db.execute("INSERT INTO users (old_id, name) VALUES (?, ?)", [5, "u3"])
            csv_path = os.path.join(folder, "pets.csv")
            with open(csv_path, "w") as f:
                f.write("name,kind\nRex,dog\nTom,\n")
            quill_import.from_csv(csv_path, new, KEY)
            with quill.connect(new, KEY) as db:
                self.assertEqual(db.execute("SELECT name, kind FROM pets ORDER BY name"),
                                 [("Rex", "dog"), ("Tom", None)])


class ExportTest(unittest.TestCase):
    def test_round_trip_through_sqlite_and_csv(self):
        import sqlite3

        import quill_export

        with tempfile.TemporaryDirectory() as folder:
            d = os.path.join(folder, "a.quill")
            with quill.connect(d, KEY) as db:
                db.execute("make t (name text, price real, ok bool)")
                db.execute("CREATE UNIQUE INDEX ON t (name)")
                db.execute("CREATE INDEX ON t (ok, price)")
                db.executemany("INSERT INTO t (name, price, ok) VALUES (?, ?, ?)",
                               [["n%d" % i, i / 4, i % 2 == 0] for i in range(12000)])
            out = os.path.join(folder, "out.sqlite")
            self.assertEqual(quill_export.to_sqlite(d, out, KEY), ["t: 12000 rows"])
            c = sqlite3.connect(out)
            self.assertEqual(c.execute("SELECT COUNT(*), SUM(price) FROM t").fetchone(), (12000, sum(i / 4 for i in range(12000))))
            self.assertEqual(c.execute("SELECT id, name, price FROM t WHERE name = 'n7'").fetchone(), (8, "n7", 1.75))
            with self.assertRaises(sqlite3.IntegrityError):
                c.execute("INSERT INTO t (id, name) VALUES (99999, 'n7')")
            self.assertEqual(len(c.execute("PRAGMA index_list(t)").fetchall()), 2)
            c.close()
            self.assertEqual(quill_export.to_csv(d, os.path.join(folder, "csv"), KEY), ["t: 12000 rows"])
            with open(os.path.join(folder, "csv", "t.csv")) as f:
                self.assertEqual(next(f).strip(), "id,name,price,ok")
                self.assertEqual(sum(1 for _ in f), 12000)
            # and back again
            import quill_import

            back = os.path.join(folder, "b.quill")
            quill_import.from_sqlite(out, back, KEY)
            with quill.connect(back, KEY) as db:
                self.assertEqual(db.execute("SELECT COUNT(*) FROM t"), [(12000,)])


if __name__ == "__main__":
    unittest.main()
