import java.io.ByteArrayOutputStream;
import java.lang.foreign.Arena;
import java.lang.foreign.FunctionDescriptor;
import java.lang.foreign.Linker;
import java.lang.foreign.MemoryLayout;
import java.lang.foreign.MemorySegment;
import java.lang.foreign.SymbolLookup;
import java.lang.foreign.ValueLayout;
import java.lang.invoke.MethodHandle;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.nio.charset.StandardCharsets;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.List;

/**
 * Quill for Java 22+ (uses the built-in foreign function API, no extra jars).
 * Run with --enable-native-access=ALL-UNNAMED. Set QUILL_LIB to the library path.
 *
 * <pre>
 * try (Quill db = Quill.connect("app.quill", System.getenv("QUILL_KEY"))) {
 *     db.execute("make users (name text, age int)");
 *     db.execute("put users name = ?, age = ?", "Ann", 31);
 *     List&lt;List&lt;Object&gt;&gt; rows = db.query("find users when age &gt; ?", 18);
 * }
 * </pre>
 * Values: null, Boolean, Integer/Long, Double, String. Errors throw QuillException.
 */
public final class Quill implements AutoCloseable {
    public static final class QuillException extends RuntimeException {
        public QuillException(String message) {
            super(message);
        }
    }

    private static final MemoryLayout BUFFER =
            MemoryLayout.structLayout(ValueLayout.ADDRESS.withName("data"), ValueLayout.JAVA_LONG.withName("len"));
    private static final Linker LINKER = Linker.nativeLinker();
    private static MethodHandle open, openChecked, anchorCall, run, backup, free, close;

    private static synchronized void load() {
        if (open != null) {
            return;
        }
        String name = System.getProperty("os.name").toLowerCase();
        String file = name.contains("win") ? "quill.dll" : name.contains("mac") ? "libquill.dylib" : "libquill.so";
        String path = System.getenv("QUILL_LIB") != null ? System.getenv("QUILL_LIB") : file;
        SymbolLookup lib = SymbolLookup.libraryLookup(Path.of(path), Arena.global());
        ValueLayout.OfLong size = ValueLayout.JAVA_LONG;
        var a = ValueLayout.ADDRESS;
        open = LINKER.downcallHandle(lib.find("quill_open").orElseThrow(),
                FunctionDescriptor.of(a, a, size, a, size, a));
        openChecked = LINKER.downcallHandle(lib.find("quill_open_checked").orElseThrow(),
                FunctionDescriptor.of(a, a, size, a, size, a, size, a));
        anchorCall = LINKER.downcallHandle(lib.find("quill_anchor").orElseThrow(), FunctionDescriptor.of(BUFFER, a));
        run = LINKER.downcallHandle(lib.find("quill_run").orElseThrow(),
                FunctionDescriptor.of(BUFFER, a, a, size, a, size, ValueLayout.JAVA_INT));
        backup = LINKER.downcallHandle(lib.find("quill_backup").orElseThrow(),
                FunctionDescriptor.of(BUFFER, a, a, size));
        free = LINKER.downcallHandle(lib.find("quill_free").orElseThrow(), FunctionDescriptor.ofVoid(BUFFER));
        close = LINKER.downcallHandle(lib.find("quill_close").orElseThrow(), FunctionDescriptor.ofVoid(a));
    }

    private MemorySegment db;

    private Quill(MemorySegment db) {
        this.db = db;
    }

    public static Quill connect(String path, String key) {
        return connect(path, key, null);
    }

    /**
     * Pass an anchor (from {@link #anchor()}, stored where the database file cannot
     * reach it) to refuse a file that was rolled back, truncated or swapped.
     */
    public static Quill connect(String path, String key, String anchor) {
        load();
        try (Arena arena = Arena.ofConfined()) {
            MemorySegment p = bytes(arena, path.getBytes(StandardCharsets.UTF_8));
            MemorySegment k = bytes(arena, key.getBytes(StandardCharsets.UTF_8));
            MemorySegment error = arena.allocate(BUFFER);
            MemorySegment db;
            if (anchor == null) {
                db = (MemorySegment) open.invokeExact(p, p.byteSize(), k, k.byteSize(), error);
            } else {
                MemorySegment a = bytes(arena, anchor.getBytes(StandardCharsets.UTF_8));
                db = (MemorySegment) openChecked.invokeExact(p, p.byteSize(), k, k.byteSize(), a, a.byteSize(), error);
            }
            if (db.equals(MemorySegment.NULL)) {
                read(error);
            }
            return new Quill(db);
        } catch (QuillException e) {
            throw e;
        } catch (Throwable t) {
            throw new QuillException(String.valueOf(t));
        }
    }

    /** Queries return a list of rows. */
    @SuppressWarnings("unchecked")
    public List<List<Object>> query(String command, Object... params) {
        Object r = call(command, params.length == 0 ? new byte[0] : pack(List.of(List.of(params))), 0);
        return r instanceof List ? (List<List<Object>>) r : List.of();
    }

    /** Writes return the new id (for put) or the number of rows changed. */
    public long execute(String command, Object... params) {
        Object r = call(command, params.length == 0 ? new byte[0] : pack(List.of(List.of(params))), 0);
        return r instanceof Long n ? n : 0;
    }

    /** Repeat a write for every row, in one all-or-nothing transaction. */
    public long executeMany(String command, List<List<Object>> rows) {
        Object r = call(command, pack(rows), 1);
        return r instanceof Long n ? n : 0;
    }

    /** A text to store where the database file cannot reach it; see {@link #connect(String, String, String)}. */
    @SuppressWarnings("unchecked")
    public synchronized String anchor() {
        open();
        try (Arena arena = Arena.ofConfined()) {
            List<List<Object>> rows = (List<List<Object>>) read(
                    (MemorySegment) anchorCall.invokeExact((java.lang.foreign.SegmentAllocator) arena, db));
            return (String) rows.get(0).get(0);
        } catch (QuillException e) {
            throw e;
        } catch (Throwable t) {
            throw new QuillException(String.valueOf(t));
        }
    }

    /** Copy to a new encrypted file while the database stays open. */
    public void backup(String to) {
        synchronized (this) {
            open();
            try (Arena arena = Arena.ofConfined()) {
                MemorySegment t = bytes(arena, to.getBytes(StandardCharsets.UTF_8));
                read((MemorySegment) backup.invokeExact((java.lang.foreign.SegmentAllocator) arena, db, t, t.byteSize()));
            } catch (QuillException e) {
                throw e;
            } catch (Throwable t) {
                throw new QuillException(String.valueOf(t));
            }
        }
    }

    @Override
    public synchronized void close() {
        if (db != null) {
            try {
                close.invokeExact(db);
            } catch (Throwable t) {
                throw new QuillException(String.valueOf(t));
            }
            db = null;
        }
    }

    private void open() {
        if (db == null) {
            throw new QuillException("database is closed");
        }
    }

    private synchronized Object call(String command, byte[] params, int many) {
        open();
        try (Arena arena = Arena.ofConfined()) {
            MemorySegment c = bytes(arena, command.getBytes(StandardCharsets.UTF_8));
            MemorySegment p = bytes(arena, params);
            return read((MemorySegment) run.invokeExact((java.lang.foreign.SegmentAllocator) arena, db, c, c.byteSize(), p,
                    p.byteSize(), many));
        } catch (QuillException e) {
            throw e;
        } catch (Throwable t) {
            throw new QuillException(String.valueOf(t));
        }
    }

    private static MemorySegment bytes(Arena arena, byte[] data) {
        MemorySegment segment = arena.allocate(Math.max(1, data.length));
        MemorySegment.copy(MemorySegment.ofArray(data), 0, segment, 0, data.length);
        return segment.asSlice(0, data.length);
    }

    private static Object read(MemorySegment buffer) {
        byte[] data;
        try {
            MemorySegment data0 = buffer.get(ValueLayout.ADDRESS, 0);
            long len = buffer.get(ValueLayout.JAVA_LONG, 8);
            data = data0.reinterpret(len).toArray(ValueLayout.JAVA_BYTE);
            try (Arena arena = Arena.ofConfined()) {
                MemorySegment copy = arena.allocate(BUFFER);
                MemorySegment.copy(buffer, 0, copy, 0, 16);
                free.invokeExact(copy);
            }
        } catch (Throwable t) {
            throw new QuillException(String.valueOf(t));
        }
        return unpack(data);
    }

    private static byte[] pack(List<List<Object>> rows) {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        u32(out, rows.size());
        for (List<Object> row : rows) {
            u32(out, row.size());
            for (Object v : row) {
                if (v == null) {
                    out.write(0);
                } else if (v instanceof Boolean b) {
                    out.write(1);
                    out.write(b ? 1 : 0);
                } else if (v instanceof Integer || v instanceof Long || v instanceof Short || v instanceof Byte) {
                    out.write(2);
                    out.writeBytes(ByteBuffer.allocate(8).order(ByteOrder.LITTLE_ENDIAN).putLong(((Number) v).longValue()).array());
                } else if (v instanceof Double || v instanceof Float) {
                    double d = ((Number) v).doubleValue();
                    if (Double.isNaN(d) || Double.isInfinite(d)) {
                        throw new QuillException("numbers must be finite");
                    }
                    out.write(4);
                    out.writeBytes(ByteBuffer.allocate(8).order(ByteOrder.LITTLE_ENDIAN).putDouble(d).array());
                } else if (v instanceof String s) {
                    byte[] data = s.getBytes(StandardCharsets.UTF_8);
                    out.write(3);
                    u32(out, data.length);
                    out.writeBytes(data);
                } else {
                    throw new QuillException("parameters must be null, boolean, number or string");
                }
            }
        }
        return out.toByteArray();
    }

    private static void u32(ByteArrayOutputStream out, int n) {
        out.writeBytes(ByteBuffer.allocate(4).order(ByteOrder.LITTLE_ENDIAN).putInt(n).array());
    }

    private static Object unpack(byte[] data) {
        ByteBuffer b = ByteBuffer.wrap(data).order(ByteOrder.LITTLE_ENDIAN);
        if (data.length == 0) {
            throw new QuillException("empty reply");
        }
        int status = b.get();
        if (status == 0) {
            int n = b.getInt();
            throw new QuillException(new String(data, 5, n, StandardCharsets.UTF_8));
        }
        if (status == 1) {
            return b.getLong();
        }
        int columns = b.getInt();
        for (int i = 0; i < columns; i++) {
            int skip = b.getInt();
            b.position(b.position() + skip);
        }
        int count = b.getInt();
        List<List<Object>> rows = new ArrayList<>(count);
        for (int r = 0; r < count; r++) {
            List<Object> row = new ArrayList<>(columns);
            for (int c = 0; c < columns; c++) {
                switch (b.get()) {
                    case 1 -> row.add(b.get() == 1);
                    case 2 -> row.add(b.getLong());
                    case 3 -> {
                        byte[] s = new byte[b.getInt()];
                        b.get(s);
                        row.add(new String(s, StandardCharsets.UTF_8));
                    }
                    case 4 -> row.add(b.getDouble());
                    default -> row.add(null);
                }
            }
            rows.add(row);
        }
        return rows;
    }
}
