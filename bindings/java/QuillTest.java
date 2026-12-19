import java.nio.file.Files;
import java.util.ArrayList;
import java.util.List;

public class QuillTest {
    static void check(boolean ok, String what) {
        if (!ok) {
            System.err.println("FAIL: " + what);
            System.exit(1);
        }
    }

    public static void main(String[] args) throws Exception {
        String key = "a test passphrase, long enough";
        String file = Files.createTempDirectory("quill").resolve("a.quill").toString();
        String anchor;
        try (Quill db = Quill.connect(file, key)) {
            db.execute("make t (name text, n int, price real, ok bool)");
            check(db.execute("put t name = ?, n = ?, price = ?, ok = ?", "Ann", -31, 2.5, true) == 1, "id");
            List<List<Object>> rows = new ArrayList<>();
            for (int i = 1; i <= 2000; i++) {
                rows.add(List.of("n" + i, i, i / 4.0, i % 2 == 0));
            }
            db.executeMany("INSERT INTO t (name, n, price, ok) VALUES (?, ?, ?, ?)", rows);
            check(db.query("SELECT COUNT(*) FROM t").get(0).get(0).equals(2001L), "count");
            check(db.query("SELECT name, n, price, ok FROM t WHERE n = ?", -31).toString().equals("[[Ann, -31, 2.5, true]]"), "row");
            try {
                db.query("SELECT * FROM t WHERE name = \"x\"");
                check(false, "literal refused");
            } catch (Quill.QuillException e) {
            }
            try {
                db.execute("put t n = ?", "x");
                check(false, "wrong type");
            } catch (Quill.QuillException e) {
            }
            anchor = db.anchor();
            check(anchor.startsWith("q1-"), "anchor");
            db.backup(file + ".bak");
        }
        try {
            Quill.connect(file, "the wrong passphrase, also long");
            check(false, "wrong key");
        } catch (Quill.QuillException e) {
        }
        Quill.connect(file, key, anchor).close();
        try {
            Quill.connect(file + ".bak", key, "q1-00-999999");
            check(false, "newer anchor refused");
        } catch (Quill.QuillException e) {
        }
        try (Quill again = Quill.connect(file + ".bak", key)) {
            check(again.query("SELECT COUNT(*) FROM t").get(0).get(0).equals(2001L), "backup");
        }
        System.out.println("Java binding OK");
    }
}
