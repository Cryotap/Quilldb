<?php
/**
 * Quill for PHP 7.4+. One file. Needs the FFI extension and the Quill library.
 *
 *     $db = Quill::connect("app.quill", getenv("QUILL_KEY"));
 *     $db->execute("make users (name text, age int)");
 *     $db->execute("put users name = ?, age = ?", ["Ann", 31]);
 *     print_r($db->execute("find users when age > ?", [18]));  // [[1, "Ann", 31]]
 *
 * Under a web server, FFI must be allowed: set `ffi.enable=true` (or preload
 * this file) in php.ini. Set QUILL_LIB to the library's full path, or put
 * libquill.so / libquill.dylib / quill.dll next to this file.
 * Values: null, bool, int, float and string. Errors throw QuillError.
 */

class QuillError extends RuntimeException
{
}

final class Quill
{
    private static $ffi = null;

    private $db;

    /**
     * Pass an anchor (from `anchor()`, stored somewhere the database file cannot
     * reach) to refuse a file that was rolled back, truncated or swapped.
     */
    public static function connect(string $path, string $key, ?string $anchor = null): Quill
    {
        return new Quill($path, $key, $anchor);
    }

    private static function ffi()
    {
        if (self::$ffi === null) {
            if (!extension_loaded('ffi')) {
                throw new QuillError('the PHP FFI extension is not enabled');
            }
            $names = ['Linux' => 'libquill.so', 'Darwin' => 'libquill.dylib', 'Windows' => 'quill.dll'];
            $file = getenv('QUILL_LIB') ?: __DIR__ . DIRECTORY_SEPARATOR . ($names[PHP_OS_FAMILY] ?? 'libquill.so');
            self::$ffi = FFI::cdef('
                typedef struct quill_db quill_db;
                typedef struct { uint8_t *data; size_t len; } quill_buffer;
                quill_db *quill_open(const char *path, size_t path_len, const char *key, size_t key_len, quill_buffer *error);
                quill_db *quill_open_checked(const char *path, size_t path_len, const char *key, size_t key_len, const char *anchor, size_t anchor_len, quill_buffer *error);
                quill_buffer quill_anchor(const quill_db *db);
                quill_buffer quill_run(const quill_db *db, const char *command, size_t command_len, const char *params, size_t params_len, int32_t many);
                quill_buffer quill_backup(const quill_db *db, const char *to, size_t to_len);
                void quill_free(quill_buffer buffer);
                void quill_close(quill_db *db);
            ', $file);
        }
        return self::$ffi;
    }

    private function __construct(string $path, string $key, ?string $anchor)
    {
        $ffi = self::ffi();
        $error = $ffi->new('quill_buffer');
        $this->db = $anchor === null
            ? $ffi->quill_open($path, strlen($path), $key, strlen($key), FFI::addr($error))
            : $ffi->quill_open_checked($path, strlen($path), $key, strlen($key), $anchor, strlen($anchor), FFI::addr($error));
        if ($this->db === null || FFI::isNull($this->db)) {
            self::read($error);
        }
    }

    /** Queries return a list of rows, `put` the new id, other writes a count. */
    public function execute(string $command, array $params = [])
    {
        return $this->run($command, $params ? self::pack([$params]) : '', 0);
    }

    /** Repeat a write for every row, in one all-or-nothing transaction. */
    public function executeMany(string $command, array $rows)
    {
        return $this->run($command, self::pack($rows), 1);
    }

    /** A text to store where the database file cannot reach it; see `connect`. */
    public function anchor(): string
    {
        $this->open();
        return self::read(self::ffi()->quill_anchor($this->db))[0][0];
    }

    /** Copy to a new encrypted file while the database stays open. */
    public function backup(string $to): void
    {
        $this->open();
        self::read(self::ffi()->quill_backup($this->db, $to, strlen($to)));
    }

    public function close(): void
    {
        if ($this->db !== null) {
            self::ffi()->quill_close($this->db);
            $this->db = null;
        }
    }

    public function __destruct()
    {
        $this->close();
    }

    private function open(): void
    {
        if ($this->db === null) {
            throw new QuillError('database is closed');
        }
    }

    private function run(string $command, string $params, int $many)
    {
        $this->open();
        $ffi = self::ffi();
        $buffer = $ffi->quill_run($this->db, $command, strlen($command), $params, strlen($params), $many);
        return self::read($buffer);
    }

    private static function read($buffer)
    {
        $ffi = self::ffi();
        try {
            $data = FFI::string($buffer->data, $buffer->len);
        } finally {
            $ffi->quill_free($buffer);
        }
        return self::unpack($data);
    }

    private static function pack(array $rows): string
    {
        $out = pack('V', count($rows));
        foreach ($rows as $row) {
            $out .= pack('V', count($row));
            foreach ($row as $v) {
                if ($v === null) {
                    $out .= "\0";
                } elseif (is_bool($v)) {
                    $out .= "\1" . ($v ? "\1" : "\0");
                } elseif (is_int($v)) {
                    $out .= "\2" . pack('P', $v);
                } elseif (is_float($v)) {
                    if (is_nan($v) || is_infinite($v)) {
                        throw new QuillError('numbers must be finite');
                    }
                    $out .= "\4" . pack('e', $v);
                } elseif (is_string($v)) {
                    $out .= "\3" . pack('V', strlen($v)) . $v;
                } else {
                    throw new QuillError('parameters must be null, bool, int, float or string');
                }
            }
        }
        return $out;
    }

    private static function unpack(string $data)
    {
        if ($data === '') {
            throw new QuillError('empty reply');
        }
        $status = ord($data[0]);
        if ($status === 0) {
            throw new QuillError(substr($data, 5));
        }
        if ($status === 1) {
            return unpack('P', substr($data, 1, 8))[1];
        }
        $at = 1;
        $u32 = function () use ($data, &$at) {
            $n = unpack('V', substr($data, $at, 4))[1];
            $at += 4;
            return $n;
        };
        $columns = $u32();
        for ($i = 0; $i < $columns; $i++) {
            $at += $u32();
        }
        $count = $u32();
        $rows = [];
        for ($r = 0; $r < $count; $r++) {
            $row = [];
            for ($c = 0; $c < $columns; $c++) {
                $kind = ord($data[$at++]);
                if ($kind === 2) {
                    $row[] = unpack('q', substr($data, $at, 8))[1];
                    $at += 8;
                } elseif ($kind === 3) {
                    $n = $u32();
                    $row[] = substr($data, $at, $n);
                    $at += $n;
                } elseif ($kind === 4) {
                    $row[] = unpack('e', substr($data, $at, 8))[1];
                    $at += 8;
                } elseif ($kind === 1) {
                    $row[] = $data[$at++] === "\1";
                } else {
                    $row[] = null;
                }
            }
            $rows[] = $row;
        }
        return $rows;
    }
}
