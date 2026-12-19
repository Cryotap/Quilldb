"""Quill for Python. One file, standard library only, plus the Quill library.

    import os, quill
    with quill.connect("app.quill", os.environ["QUILL_KEY"]) as db:
        db.execute("make users (name text, age int)")
        db.execute("put users name = ?, age = ?", ["Ann", 31])
        print(db.execute("find users when age > ?", [18]))   # [(1, 'Ann', 31)]
"""
import ctypes
import os
import struct
import sys
from pathlib import Path

__all__ = ["connect", "Error"]


# The compiled module is much faster; without it, ctypes is used.
try:
    if os.environ.get("QUILL_PURE"):
        raise ImportError
    import _quillfast as _fast
except ImportError:
    _fast = None


class Error(Exception):
    pass


if _fast:
    Error = _fast.Error  # noqa: F811


class _Buffer(ctypes.Structure):
    _fields_ = [("data", ctypes.c_void_p), ("len", ctypes.c_size_t)]


def _load():
    name = {"win32": "quill.dll", "darwin": "libquill.dylib"}.get(sys.platform, "libquill.so")
    # Only an explicit path or this file's folder, never the current directory.
    lib = ctypes.CDLL(os.environ.get("QUILL_LIB") or str(Path(__file__).resolve().parent / name))
    size, text = ctypes.c_size_t, ctypes.c_char_p
    lib.quill_open.restype = ctypes.c_void_p
    lib.quill_open.argtypes = [text, size, text, size, ctypes.POINTER(_Buffer)]
    lib.quill_open_checked.restype = ctypes.c_void_p
    lib.quill_open_checked.argtypes = [text, size, text, size, text, size, ctypes.POINTER(_Buffer)]
    lib.quill_anchor.restype = _Buffer
    lib.quill_anchor.argtypes = [ctypes.c_void_p]
    lib.quill_run.restype = _Buffer
    lib.quill_run.argtypes = [ctypes.c_void_p, text, size, text, size, ctypes.c_int32]
    lib.quill_backup.restype = _Buffer
    lib.quill_backup.argtypes = [ctypes.c_void_p, text, size]
    lib.quill_free.argtypes = [_Buffer]
    lib.quill_close.argtypes = [ctypes.c_void_p]
    return lib


_lib = None
_u32 = struct.Struct("<I").pack
_int = struct.Struct("<Bq").pack
_read_u32 = struct.Struct("<I").unpack_from
_read_i64 = struct.Struct("<q").unpack_from


def _pack(rows):
    out = [_u32(len(rows))]
    add = out.append
    for row in rows:
        add(_u32(len(row)))
        for v in row:
            if v is None:
                add(b"\0")
            elif v is True or v is False:
                add(b"\1\1" if v else b"\1\0")
            elif type(v) is int:
                if not -(2**63) <= v < 2**63:
                    raise Error("integer out of range")
                add(_int(2, v))
            elif isinstance(v, str):
                data = v.encode()
                add(b"\3" + _u32(len(data)) + data)
            elif type(v) is float:
                add(b"\4" + struct.pack("<d", v))
            else:
                raise Error("parameters must be None, bool, int, float or str")
    return b"".join(out)


def _unpack(data):
    if data[0] == 0:
        raise Error(data[5:].decode())
    if data[0] == 1:
        return int.from_bytes(data[1:9], "little")

    at = 1

    def length():
        nonlocal at
        at += 4
        return _read_u32(data, at - 4)[0]

    def take(n):
        nonlocal at
        at += n
        return data[at - n : at]

    columns = length()
    for _ in range(columns):
        take(length())
    count = length()
    values = []
    for _ in range(count * columns):
        kind = data[at]
        at += 1
        if kind == 2:
            values.append(_read_i64(data, at)[0])
            at += 8
        elif kind == 3:
            values.append(take(length()).decode())
        elif kind == 4:
            values.append(struct.unpack("<d", take(8))[0])
        elif kind == 1:
            values.append(take(1) == b"\1")
        else:
            values.append(None)
    return list(zip(*[iter(values)] * columns))


class Connection:
    def __init__(self, path, key, anchor=None):
        global _lib
        path = os.fsencode(path)
        if _fast:
            self._db = _fast.open(path, key) if anchor is None else _fast.open(path, key, anchor)
            return
        _lib = _lib or _load()
        key = key.encode()
        error = _Buffer()
        if anchor is None:
            self._db = _lib.quill_open(path, len(path), key, len(key), ctypes.byref(error))
        else:
            a = anchor.encode()
            self._db = _lib.quill_open_checked(path, len(path), key, len(key), a, len(a), ctypes.byref(error))
        if not self._db:
            self._read(error)

    def _read(self, buffer):
        try:
            return _unpack(ctypes.string_at(buffer.data, buffer.len))
        finally:
            _lib.quill_free(buffer)

    def _run(self, command, params, many):
        if not self._db:
            raise Error("database is closed")
        if _fast:
            return _fast.run(self._db, command, params, many)
        command = command.encode()
        return self._read(
            _lib.quill_run(self._db, command, len(command), params, len(params), many)
        )

    def execute(self, command, params=()):
        """Queries return a list of tuples, `put` the new id, other writes a count."""
        if not _fast:
            params = _pack([params]) if params else b""
        return self._run(command, params, False)

    def executemany(self, command, rows):
        """Repeat a write for every row, in one all-or-nothing transaction."""
        rows = list(rows)
        return self._run(command, rows if _fast else _pack(rows), True)

    def backup(self, to):
        """Copy to a new encrypted file while the database stays open."""
        if not self._db:
            raise Error("database is closed")
        to = os.fsencode(to)
        if _fast:
            _fast.backup(self._db, to)
        else:
            self._read(_lib.quill_backup(self._db, to, len(to)))

    def anchor(self):
        """A text to store where the database file cannot reach it. Pass it back as
        `connect(path, key, anchor=...)` to refuse a rolled-back or truncated file."""
        if not self._db:
            raise Error("database is closed")
        if _fast:
            return _fast.anchor(self._db)[0][0]
        return self._read(_lib.quill_anchor(self._db))[0][0]

    def close(self):
        """Without the compiled module, do not close while another thread uses it."""
        if self._db:
            (_fast.close if _fast else _lib.quill_close)(self._db)
            self._db = None

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.close()


def connect(path, key, anchor=None):
    return Connection(path, key, anchor)
