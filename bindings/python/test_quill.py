import tempfile
import threading
import unittest

import quill

KEY = "a test passphrase, long enough"


class QuillTest(unittest.TestCase):
    def test_round_trip(self):
        with tempfile.TemporaryDirectory() as d:
            with quill.connect(d, KEY) as db:
                db.execute("make t (name text, n int, ok bool)")
                row = ["Zoë \0 ?", -(2**63), True]
                self.assertEqual(db.execute("put t name = ?, n = ?, ok = ?", row), 1)
                self.assertEqual(db.execute("put t name = ?", [None]), 1)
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

    def test_threads_and_close(self):
        with tempfile.TemporaryDirectory() as d:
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


if __name__ == "__main__":
    unittest.main()
