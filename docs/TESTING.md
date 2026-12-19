# Testing Quill: a guide for testers

Thank you for trying Quill. It is new, **has not been independently audited,
and should not hold data you cannot afford to lose** until it has had real use.
Please keep a copy of anything you put in it.

## What to try

Pick what fits you. Each takes under an hour.

1. **Use it for real, on throwaway data.** Follow the README, load a dataset
   you know (import a SQLite file with `quill_import.py`), and check the
   results against the original. Anything that differs is a bug.
2. **Move it across a language.** Write data from one wrapper (say Python) and
   read it from another (PHP, Go, Java, Node). They must agree exactly.
3. **Try to inject.** Build commands from hostile input in the safe entry
   points (`execute` with `?`). Any value that changes a command's meaning is a
   serious bug. See `docs/THREAT_MODEL.md`.
4. **Break the file.** Copy a database, damage it (flip bytes, truncate it,
   swap blocks between two databases), and open it. Correct behaviour is an
   error, never wrong data and never a crash.
5. **Kill it.** Run a heavy write loop and kill the process (or cut the power on
   a spare machine or VM) at random. After restart, everything reported as
   saved must be there and no batch may be half applied.
6. **Stress it.** Many threads, large values (megabytes), millions of rows,
   a full disk, a file on a network share or a cloud-synced folder, very long
   names, unusual Unicode.
7. **Read the cryptography.** If you review code, start with the list at the end
   of `docs/THREAT_MODEL.md`.
8. **Read the docs as a newcomer.** Where did you get stuck or guess?

## How to report

Open an issue at https://github.com/Cryotap/Quilldb/issues with:

- what you did (the shortest steps that show it), what you expected, what happened;
- your system, Quill version (`v0.2.0`), and language wrapper;
- for a crash or wrong data: the exact commands, and the database file only if
  it holds nothing private (it is encrypted, but share it only if you are sure).

**Security problems:** do not post them publicly. Use the repository's
"Report a vulnerability" button under the Security tab, or contact the owner
directly.

## Useful numbers

`bench/` and `bindings/python/bench.py` reproduce the speed comparison with
SQLite. Results on shared CI machines vary a lot; run it on your own machine
and report what you see, especially on Windows and macOS.
