package quill

import (
	"fmt"
	"path/filepath"
	"testing"
)

const key = "a test passphrase, long enough"

func TestRoundTrip(t *testing.T) {
	file := filepath.Join(t.TempDir(), "a.quill")
	db, err := Connect(file, key)
	if err != nil {
		t.Fatal(err)
	}
	must := func(_ any, err error) {
		t.Helper()
		if err != nil {
			t.Fatal(err)
		}
	}
	must(db.Execute("make t (name text, n int, price real, ok bool)"))
	id, err := db.Execute("put t name = ?, n = ?, price = ?, ok = ?", "Ann", -31, 2.5, true)
	if err != nil || id != 1 {
		t.Fatal(id, err)
	}
	rows := make([][]any, 0, 2000)
	for i := 1; i <= 2000; i++ {
		rows = append(rows, []any{fmt.Sprintf("n%d", i), i, float64(i) / 4, i%2 == 0})
	}
	must(db.ExecuteMany("INSERT INTO t (name, n, price, ok) VALUES (?, ?, ?, ?)", rows))
	got, err := db.Query("SELECT name, n, price, ok FROM t WHERE n = ?", -31)
	want := []any{"Ann", int64(-31), 2.5, true}
	if err != nil || len(got) != 1 || fmt.Sprint(got[0]) != fmt.Sprint(want) {
		t.Fatal(got, err)
	}
	n, _ := db.Query("SELECT COUNT(*) FROM t")
	if n[0][0] != int64(2001) {
		t.Fatal(n)
	}
	if _, err := db.Query("SELECT * FROM t WHERE name = \"x\""); err == nil {
		t.Fatal("a literal should be refused")
	}
	if _, err := db.Execute("put t n = ?", "x"); err == nil {
		t.Fatal("wrong type should fail")
	}
	if err := db.Backup(file + ".bak"); err != nil {
		t.Fatal(err)
	}
	db.Close()
	if _, err := Connect(file, "the wrong passphrase, also long"); err == nil {
		t.Fatal("wrong key should fail")
	}
	again, err := Connect(file+".bak", key)
	if err != nil {
		t.Fatal(err)
	}
	defer again.Close()
	if c, _ := again.Query("SELECT COUNT(*) FROM t"); c[0][0] != int64(2001) {
		t.Fatal(c)
	}
}
