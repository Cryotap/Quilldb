'use strict';
/**
 * Quill for Node.js 18+ (TypeScript types in quill.d.ts). The npm package carries the Quill
 * library for Linux, macOS and Windows; QUILL_LIB overrides it.
 *
 *   const { connect } = require('./quill');
 *   const db = connect('app.quill', process.env.QUILL_KEY);
 *   db.execute('make users (name text, age int)');
 *   db.execute('put users name = ?, age = ?', ['Ann', 31]);
 *   db.execute('find users when age > ?', [18]);   // [[1, 'Ann', 31]]
 *
 * Values: null, boolean, bigint or integer number, a number with a fraction
 * (stored as real), and string. Whole numbers go in as integers; write 2.0 as
 * `Quill.real(2)` to force a decimal.
 */
const path = require('path');

let lib;
function load() {
  if (lib) return lib;
  const koffi = require('koffi');
  const names = { win32: 'quill.dll', darwin: 'libquill.dylib' };
  const name = names[process.platform] || 'libquill.so';
  // QUILL_LIB wins; then the library shipped inside the npm package; then next to this file.
  const shipped = path.join(__dirname, 'prebuilds', process.platform + '-' + process.arch, name);
  const file = process.env.QUILL_LIB || (require('fs').existsSync(shipped) ? shipped : path.join(__dirname, name));
  const native = koffi.load(file);
  const Buf = koffi.struct('quill_buffer', { data: 'void *', len: 'size_t' });
  lib = {
    koffi,
    open: native.func('void *quill_open(const char *path, size_t pl, const char *key, size_t kl, _Out_ quill_buffer *error)'),
    run: native.func('quill_buffer quill_run(void *db, const char *cmd, size_t cl, const uint8_t *params, size_t pl, int32_t many)'),
    openChecked: native.func('void *quill_open_checked(const char *path, size_t pl, const char *key, size_t kl, const char *anchor, size_t al, _Out_ quill_buffer *error)'),
    anchor: native.func('quill_buffer quill_anchor(void *db)'),
    backup: native.func('quill_buffer quill_backup(void *db, const char *to, size_t tl)'),
    free: native.func('void quill_free(quill_buffer b)'),
    close: native.func('void quill_close(void *db)'),
    Buf,
  };
  return lib;
}

class QuillError extends Error {}

class Real {
  constructor(n) {
    this.n = n;
  }
}

function pack(rows) {
  const parts = [];
  const u32 = (n) => {
    const b = Buffer.alloc(4);
    b.writeUInt32LE(n);
    parts.push(b);
  };
  u32(rows.length);
  for (const row of rows) {
    u32(row.length);
    for (const v of row) {
      if (v === null || v === undefined) parts.push(Buffer.from([0]));
      else if (typeof v === 'boolean') parts.push(Buffer.from([1, v ? 1 : 0]));
      else if (typeof v === 'bigint' || (typeof v === 'number' && Number.isInteger(v) && Number.isSafeInteger(v))) {
        const b = Buffer.alloc(9);
        b[0] = 2;
        b.writeBigInt64LE(BigInt(v), 1);
        parts.push(b);
      } else if (v instanceof Real || typeof v === 'number') {
        const n = v instanceof Real ? v.n : v;
        if (!Number.isFinite(n)) throw new QuillError('numbers must be finite');
        const b = Buffer.alloc(9);
        b[0] = 4;
        b.writeDoubleLE(n, 1);
        parts.push(b);
      } else if (typeof v === 'string') {
        const s = Buffer.from(v, 'utf8');
        parts.push(Buffer.from([3]));
        u32(s.length);
        parts.push(s);
      } else throw new QuillError('parameters must be null, boolean, number, bigint or string');
    }
  }
  return Buffer.concat(parts);
}

function unpack(data) {
  if (data.length === 0) throw new QuillError('empty reply');
  if (data[0] === 0) throw new QuillError(data.subarray(5, 5 + data.readUInt32LE(1)).toString('utf8'));
  if (data[0] === 1) return Number(data.readBigUInt64LE(1));
  let at = 1;
  const u32 = () => {
    at += 4;
    return data.readUInt32LE(at - 4);
  };
  const columns = u32();
  for (let i = 0; i < columns; i++) {
    const skip = u32(); // not `at += u32()`: `at` is read before u32() moves it
    at += skip;
  }
  const count = u32();
  if (count > data.length) throw new QuillError('damaged reply');
  const rows = [];
  for (let r = 0; r < count; r++) {
    const row = [];
    for (let c = 0; c < columns; c++) {
      const kind = data[at++];
      if (kind === 1) row.push(data[at++] === 1);
      else if (kind === 2) {
        const n = data.readBigInt64LE(at);
        at += 8;
        row.push(n >= -9007199254740991n && n <= 9007199254740991n ? Number(n) : n);
      } else if (kind === 3) {
        const n = u32();
        row.push(data.subarray(at, at + n).toString('utf8'));
        at += n;
      } else if (kind === 4) {
        row.push(data.readDoubleLE(at));
        at += 8;
      } else row.push(null);
    }
    rows.push(row);
  }
  return rows;
}

function read(buffer) {
  const { koffi } = load();
  let bytes;
  try {
    bytes = Buffer.from(koffi.decode(buffer.data, 'uint8_t', Number(buffer.len)));
  } finally {
    load().free(buffer);
  }
  return unpack(bytes);
}

class Connection {
  constructor(file, key, anchor) {
    const l = load();
    const p = Buffer.from(file), k = Buffer.from(key);
    const error = {};
    if (anchor === undefined || anchor === null) {
      this.db = l.open(p, p.length, k, k.length, error);
    } else {
      const a = Buffer.from(anchor);
      this.db = l.openChecked(p, p.length, k, k.length, a, a.length, error);
    }
    if (!this.db) read(error);
  }

  _run(command, params, many) {
    if (!this.db) throw new QuillError('database is closed');
    const c = Buffer.from(command);
    return read(load().run(this.db, c, c.length, params, params.length, many));
  }

  /** Queries return an array of rows, `put` the new id, other writes a count. */
  execute(command, params = []) {
    return this._run(command, params.length ? pack([params]) : Buffer.alloc(0), 0);
  }

  /** Repeat a write for every row, in one all-or-nothing transaction. */
  executeMany(command, rows) {
    return this._run(command, pack(rows), 1);
  }

  /** A text to store where the database file cannot reach it; see `connect`. */
  anchor() {
    if (!this.db) throw new QuillError('database is closed');
    return read(load().anchor(this.db))[0][0];
  }

  backup(to) {
    if (!this.db) throw new QuillError('database is closed');
    const t = Buffer.from(to);
    read(load().backup(this.db, t, t.length));
  }

  close() {
    if (this.db) {
      load().close(this.db);
      this.db = null;
    }
  }
}

/** Pass an anchor (from `anchor()`) to refuse a rolled-back, truncated or swapped file. */
module.exports = { connect: (file, key, anchor) => new Connection(file, key, anchor), QuillError, Real, real: (n) => new Real(n) };
