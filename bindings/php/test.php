<?php
// php test.php   (set QUILL_LIB to the library)
require __DIR__ . '/Quill.php';
$key = 'a test passphrase, long enough';
$file = sys_get_temp_dir() . '/quill_php_' . getmypid() . '.quill';
function check($ok, $what) { if (!$ok) { fwrite(STDERR, "FAIL: $what\n"); exit(1); } }
$db = Quill::connect($file, $key);
$db->execute('make t (name text, n int, price real, ok bool)');
check($db->execute('put t name = ?, n = ?, price = ?, ok = ?', ['Ann', -31, 2.5, true]) === 1, 'put id');
$db->executeMany('INSERT INTO t (name, n, price, ok) VALUES (?, ?, ?, ?)',
    array_map(fn($i) => ["n$i", $i, $i / 4.0, $i % 2 === 0], range(1, 2000)));
check($db->execute('SELECT COUNT(*) FROM t')[0][0] === 2001, 'count');
check($db->execute('SELECT name, n, price, ok FROM t WHERE n = ?', [-31]) === [['Ann', -31, 2.5, true]], 'row');
check($db->execute('SELECT name FROM t WHERE n = ?', [7]) === [['n7']], 'lookup');
check($db->execute('SELECT SUM(price) FROM t')[0][0] === 2.5 + array_sum(array_map(fn($i) => $i / 4.0, range(1, 2000))), 'real total');
$db->execute('put t name = ?', [null]);
check($db->execute('SELECT n FROM t WHERE name IS NULL') === [[null]], 'null');
try {
    $db->execute('SELECT * FROM t WHERE name = "x"');
    check(false, 'literal refused');
} catch (QuillError $e) {
    check(strpos($e->getMessage(), '?') !== false || $e->getMessage() !== '', 'injection error');
}
try { $db->execute('put t n = ?', ['x']); check(false, 'wrong type'); } catch (QuillError $e) {}
try { $db->execute('put t n = ?', [NAN]); check(false, 'nan'); } catch (QuillError $e) {}
$anchor = $db->anchor();
check(strpos($anchor, 'q1-') === 0, 'anchor');
$db->backup($file . '.bak');
$db->close();
try { Quill::connect($file, 'the wrong passphrase, also long'); check(false, 'wrong key'); } catch (QuillError $e) {}
Quill::connect($file, $key, $anchor)->close();
try { Quill::connect($file . '.bak', $key, 'q1-00-999999'); check(false, 'foreign anchor'); } catch (QuillError $e) {}
$again = Quill::connect($file . '.bak', $key);
check($again->execute('SELECT COUNT(*) FROM t')[0][0] === 2002, 'backup readable');
$again->close();
foreach ([$file, $file . '.bak'] as $f) { @unlink($f); }
echo "PHP binding OK\n";
