// Package quill is Go bindings for Quill, over its C interface (cgo).
//
//	db, err := quill.Connect("app.quill", os.Getenv("QUILL_KEY"))
//	db.Execute("make users (name text, age int)")
//	db.Execute("put users name = ?, age = ?", "Ann", 31)
//	rows, _ := db.Query("find users when age > ?", 18)
//
// Build with CGO_CFLAGS="-I<quill>/ffi/include" and
// CGO_LDFLAGS="-L<folder with libquill> -lquill". Values are nil, bool, int64
// (or int), float64 and string. Safe to share between goroutines.
package quill

/*
#include <stdint.h>
#include <stdlib.h>
#include "quill.h"
*/
import "C"

import (
	"encoding/binary"
	"errors"
	"math"
	"sync"
	"unsafe"
)

// DB is an open database.
type DB struct {
	mu sync.RWMutex
	db *C.quill_db
}

// Connect opens or creates an encrypted database file.
func Connect(path, key string) (*DB, error) {
	return open(path, key, nil)
}

// ConnectChecked is Connect, but refuses a file older than anchor (one that was
// rolled back, truncated or swapped). Get the anchor from DB.Anchor and keep it
// where the database file cannot reach it.
func ConnectChecked(path, key, anchor string) (*DB, error) {
	return open(path, key, &anchor)
}

func open(path, key string, anchor *string) (*DB, error) {
	p, k := []byte(path), []byte(key)
	var failure C.quill_buffer
	var db *C.quill_db
	if anchor == nil {
		db = C.quill_open((*C.char)(ptr(p)), C.size_t(len(p)), (*C.char)(ptr(k)), C.size_t(len(k)), &failure)
	} else {
		a := []byte(*anchor)
		db = C.quill_open_checked((*C.char)(ptr(p)), C.size_t(len(p)), (*C.char)(ptr(k)), C.size_t(len(k)), (*C.char)(ptr(a)), C.size_t(len(a)), &failure)
	}
	if db == nil {
		_, err := read(failure)
		return nil, err
	}
	return &DB{db: db}, nil
}

func ptr(b []byte) unsafe.Pointer {
	if len(b) == 0 {
		return nil
	}
	return unsafe.Pointer(&b[0])
}

// Query runs a command that returns rows.
func (d *DB) Query(command string, params ...any) ([][]any, error) {
	r, err := d.run(command, pack([][]any{params}), 0, len(params) > 0)
	if err != nil {
		return nil, err
	}
	rows, _ := r.([][]any)
	return rows, nil
}

// Execute runs a write and returns the new id (for put) or rows changed.
func (d *DB) Execute(command string, params ...any) (uint64, error) {
	r, err := d.run(command, pack([][]any{params}), 0, len(params) > 0)
	if err != nil {
		return 0, err
	}
	n, _ := r.(uint64)
	return n, nil
}

// ExecuteMany repeats a write for every row in one all-or-nothing transaction.
func (d *DB) ExecuteMany(command string, rows [][]any) (uint64, error) {
	r, err := d.run(command, pack(rows), 1, true)
	if err != nil {
		return 0, err
	}
	n, _ := r.(uint64)
	return n, nil
}

// Anchor returns a text to store where the database file cannot reach it.
func (d *DB) Anchor() (string, error) {
	d.mu.RLock()
	defer d.mu.RUnlock()
	if d.db == nil {
		return "", errors.New("database is closed")
	}
	r, err := read(C.quill_anchor(d.db))
	if err != nil {
		return "", err
	}
	return r.([][]any)[0][0].(string), nil
}

// Backup copies to a new encrypted file while the database stays open.
func (d *DB) Backup(to string) error {
	d.mu.RLock()
	defer d.mu.RUnlock()
	if d.db == nil {
		return errors.New("database is closed")
	}
	b := []byte(to)
	_, err := read(C.quill_backup(d.db, (*C.char)(ptr(b)), C.size_t(len(b))))
	return err
}

// Close releases the database. It waits for running calls.
func (d *DB) Close() {
	d.mu.Lock()
	defer d.mu.Unlock()
	if d.db != nil {
		C.quill_close(d.db)
		d.db = nil
	}
}

func (d *DB) run(command string, params []byte, many int, withParams bool) (any, error) {
	d.mu.RLock()
	defer d.mu.RUnlock()
	if d.db == nil {
		return nil, errors.New("database is closed")
	}
	c := []byte(command)
	if !withParams {
		params = nil
	}
	return read(C.quill_run(d.db, (*C.char)(ptr(c)), C.size_t(len(c)), (*C.uint8_t)(ptr(params)), C.size_t(len(params)), C.int32_t(many)))
}

func read(b C.quill_buffer) (any, error) {
	data := C.GoBytes(unsafe.Pointer(b.data), C.int(b.len))
	C.quill_free(b)
	return unpack(data)
}

func pack(rows [][]any) []byte {
	out := binary.LittleEndian.AppendUint32(nil, uint32(len(rows)))
	for _, row := range rows {
		out = binary.LittleEndian.AppendUint32(out, uint32(len(row)))
		for _, v := range row {
			switch x := v.(type) {
			case nil:
				out = append(out, 0)
			case bool:
				if x {
					out = append(out, 1, 1)
				} else {
					out = append(out, 1, 0)
				}
			case int:
				out = binary.LittleEndian.AppendUint64(append(out, 2), uint64(x))
			case int32:
				out = binary.LittleEndian.AppendUint64(append(out, 2), uint64(int64(x)))
			case int64:
				out = binary.LittleEndian.AppendUint64(append(out, 2), uint64(x))
			case float64:
				out = binary.LittleEndian.AppendUint64(append(out, 4), math.Float64bits(x))
			case string:
				out = append(binary.LittleEndian.AppendUint32(append(out, 3), uint32(len(x))), x...)
			default:
				out = append(out, 255) // the library refuses it with a clear error
			}
		}
	}
	return out
}

func unpack(data []byte) (any, error) {
	if len(data) == 0 {
		return nil, errors.New("empty reply")
	}
	le := binary.LittleEndian
	switch data[0] {
	case 0:
		return nil, errors.New(string(data[5:]))
	case 1:
		return le.Uint64(data[1:9]), nil
	}
	at := 1
	u32 := func() int { at += 4; return int(le.Uint32(data[at-4:])) }
	columns := u32()
	for i := 0; i < columns; i++ {
		at += u32()
	}
	count := u32()
	rows := make([][]any, 0, count)
	for r := 0; r < count; r++ {
		row := make([]any, columns)
		for c := range row {
			kind := data[at]
			at++
			switch kind {
			case 1:
				row[c] = data[at] == 1
				at++
			case 2:
				row[c] = int64(le.Uint64(data[at:]))
				at += 8
			case 3:
				n := u32()
				row[c] = string(data[at : at+n])
				at += n
			case 4:
				row[c] = math.Float64frombits(le.Uint64(data[at:]))
				at += 8
			}
		}
		rows = append(rows, row)
	}
	return rows, nil
}
