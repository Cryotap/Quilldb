# Quill threat model

This is what Quill claims, what it does not, and where each claim is
implemented and tested, so an independent reviewer has something to check.
**Quill has not been independently audited.**

## What Quill protects against

| Attacker | Claim | Where |
|---|---|---|
| Someone who gets the database file, a backup or a disk image, but not the key | Cannot read any data, table names or column names; cannot change anything without detection | Every record is sealed with XChaCha20-Poly1305 under a random 256-bit data key (`core/src/vault.rs`, `engine.rs`) |
| Someone who tampers with the file (flips bits, swaps or reorders records, splices records from another file) | The database refuses to open or refuses the record; it never returns changed data | Each record's authentication covers the file id, record kind and its position. Test: `core/tests/fuzz.rs` damages a real file 120 ways and requires an error or exactly the original data |
| Someone guessing passphrases offline | Each guess costs one Argon2id derivation (19 MiB memory, 2 passes) per key slot | `derive()` in `vault.rs`; passphrases need at least 16 bytes |
| Code that builds commands from user input (injection) | `Db::run` and the Python/PHP/Go/Java/Node `execute` refuse values written into the command text; values go through `?` | `core/src/lang.rs`, `store.rs`; tests in `core/tests/db.rs` and every binding's test |
| A program crash or kill at any moment | Every change reported as saved survives; a batch is all or nothing | `core/tests/crash.rs` (100 random kills) |
| A failed or torn disk write or sync at any step | Same, and the database reopens and stays usable | `core/tests/faults.rs`: fails a write (half written) or sync at each of ~240 steps of a busy workload. Run with `--features fault-injection` |
| Someone who restores an old copy of the file | Detected only if you keep an anchor from `Db::anchor()` and open with `Db::connect_checked` | `store.rs`, `ffi/src/lib.rs`; available in Rust, Python, PHP, Go, Java and Node (tested in each). **Not** wired into the Elixir or server paths |

## What Quill does not protect against

- **A running, unlocked process.** The key is in memory while the database is
  open. Anyone who can read that process's memory, or the environment variable
  that holds the passphrase, has the key.
- **Rollback without an anchor.** A copy of the file from an earlier time is a
  valid database. Without an externally stored anchor it cannot be told apart.
- **Traffic analysis of the file.** File size, write timing and the number of
  records are visible to someone who can watch the file. Value sizes are padded
  only to the 4 KiB block.
- **A weak passphrase.** Argon2id slows guessing; it cannot rescue "password".
- **Network attackers**, beyond what TLS 1.3 gives the Elixir server. The
  server's certificate key is protected by file permissions only.
- **Real power-loss on every disk.** Quill syncs after every commit and before
  every publish, but disks and file systems that lie about syncing defeat any
  database. The crash and fault tests simulate failures; they are not a power
  cut on real hardware.
- **Side channels** (timing, cache) in the cryptographic libraries beyond what
  the `chacha20poly1305` and `argon2` crates provide.

## Cryptographic design in one page

- A random 256-bit **data key** encrypts everything.
- The data key is stored in up to eight **key slots** in the file header. A slot
  is sealed under a key made from a passphrase or recovery key (Argon2id with a
  random 16-byte salt), or under a raw 32-byte key you supply (for a key
  management service or hardware module).
- Every record uses a fresh random 24-byte nonce (XChaCha20-Poly1305), so
  nonces cannot repeat in practice, and no counter has to be kept safe across
  crashes or threads.
- The associated data of each record binds it to this file (random file id),
  its kind and its identifiers, so records cannot be moved between positions or
  files.
- Changing a passphrase rewrites one slot. `rekey` makes a new data key and
  rewrites the whole database.

## Things a reviewer should look at first

1. `core/src/vault.rs` (keys, slots, header).
2. `core/src/engine.rs`: `context()`, `seal`/`unseal` call sites, recovery
   from a damaged log, superblock selection.
3. `core/src/lang.rs`: the literal-refusing path.
4. `ffi/src/lib.rs`, the only place that uses `unsafe`.
