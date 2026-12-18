//! Encryption at rest: Argon2id turns the passphrase into a key, and
//! XChaCha20-Poly1305 encrypts and authenticates everything written to disk.
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use argon2::Argon2;
use chacha20poly1305::aead::{rand_core::RngCore, Aead, AeadCore, KeyInit, OsRng, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};

use crate::disk::{beside, io, private, sync_parent};
use crate::engine::initial_image;
use crate::Error;

pub const MIN_PASSPHRASE: usize = 16;
pub(crate) const MAGIC: &[u8; 8] = b"QUILL005";
/// Magic, spare bytes, random file id.
pub(crate) const PREFIX: usize = 40;
/// The prefix followed by its authentication.
pub(crate) const START: usize = PREFIX + NONCE + 16;
const SALT: usize = 16;
const NONCE: usize = 24;
/// The data key is sealed under each passphrase or recovery key in its own slot.
const SLOTS_AT: usize = 128;
const SLOT: usize = 96;
const SLOTS: usize = 8;
const SLOT_END: usize = SLOTS_AT + SLOT * SLOTS;

enum Secret<'a> {
    Passphrase(&'a [u8]),
    Raw(&'a [u8; 32]),
}

#[derive(Clone)]
pub struct Vault {
    cipher: XChaCha20Poly1305,
    key: [u8; 32],
    path: PathBuf,
    slots: [[u8; SLOT]; SLOTS],
    /// The slot the opening passphrase belongs to.
    matched: usize,
}

pub(crate) fn random16() -> [u8; 16] {
    let mut out = [0; 16];
    OsRng.fill_bytes(&mut out);
    out
}

fn derive(passphrase: &[u8], salt: &[u8]) -> Result<XChaCha20Poly1305, Error> {
    let mut key = [0u8; 32];
    Argon2::default()
        .hash_password_into(passphrase, salt, &mut key)
        .map_err(|_| Error::new("key derivation failed"))?;
    XChaCha20Poly1305::new_from_slice(&key).map_err(|_| Error::new("bad key"))
}

fn check_length(passphrase: &[u8]) -> Result<(), Error> {
    if passphrase.len() < MIN_PASSPHRASE {
        return Err(Error::new("encryption passphrase needs at least 16 bytes"));
    }
    Ok(())
}

/// Slots are not tied to one file, so a backup or a rewritten copy keeps them.
fn slot_context(index: usize) -> Vec<u8> {
    [MAGIC.as_slice(), &[index as u8]].concat()
}

fn seal_with(cipher: &XChaCha20Poly1305, context: &[u8], plain: &[u8]) -> Result<Vec<u8>, Error> {
    let nonce = XChaCha20Poly1305::generate_nonce(&mut OsRng);
    let sealed = cipher
        .encrypt(
            &nonce,
            Payload {
                msg: plain,
                aad: context,
            },
        )
        .map_err(|_| Error::new("encryption failed"))?;
    Ok([nonce.as_slice(), &sealed].concat())
}

fn unseal_with(cipher: &XChaCha20Poly1305, context: &[u8], sealed: &[u8]) -> Option<Vec<u8>> {
    if sealed.len() < NONCE {
        return None;
    }
    let (nonce, body) = sealed.split_at(NONCE);
    cipher
        .decrypt(
            XNonce::from_slice(nonce),
            Payload {
                msg: body,
                aad: context,
            },
        )
        .ok()
}

impl Vault {
    fn with_key(path: &Path, key: [u8; 32]) -> Result<Vault, Error> {
        Ok(Vault {
            cipher: XChaCha20Poly1305::new_from_slice(&key).map_err(|_| Error::new("bad key"))?,
            key,
            path: path.to_path_buf(),
            slots: [[0; SLOT]; SLOTS],
            matched: 0,
        })
    }

    /// Writes the data key into slot `index`, under `passphrase`.
    fn fill_slot(&mut self, index: usize, passphrase: &[u8]) -> Result<(), Error> {
        let salt = random16();
        let kek = derive(passphrase, &salt)?;
        let sealed = seal_with(&kek, &slot_context(index), &self.key)?;
        let mut slot = [0u8; SLOT];
        slot[0] = 1;
        slot[8..8 + SALT].copy_from_slice(&salt);
        slot[8 + SALT..].copy_from_slice(&sealed);
        self.slots[index] = slot;
        Ok(())
    }

    /// A new data key, opened by `passphrase`, for a file at `path`.
    pub(crate) fn fresh(path: &Path, passphrase: &[u8]) -> Result<Vault, Error> {
        check_length(passphrase)?;
        let mut key = [0u8; 32];
        OsRng.fill_bytes(&mut key);
        let mut vault = Vault::with_key(path, key)?;
        vault.fill_slot(0, passphrase)?;
        Ok(vault)
    }

    /// Unlocks the database file at `path`, creating it if it does not exist.
    pub fn open(path: impl AsRef<Path>, passphrase: &[u8]) -> Result<Vault, Error> {
        let path = path.as_ref();
        check_length(passphrase)?;
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            let mut builder = fs::DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
            builder.create(parent).map_err(io)?;
        }
        if !path.exists() {
            // Never invent a new key for data that already exists.
            if beside(path, ".users").exists() {
                return Err(Error::new(
                    "database file is missing; restore it from a backup",
                ));
            }
            return Vault::create(path, passphrase);
        }
        let mut head = Vec::new();
        fs::File::open(path)
            .and_then(|f| f.take(SLOT_END as u64).read_to_end(&mut head))
            .map_err(io)?;
        if head.len() < SLOT_END || !head.starts_with(MAGIC) {
            return Err(Error::new("not a Quill database, or it is damaged"));
        }
        Vault::unlock(path, &head, &Secret::Passphrase(passphrase))
    }

    /// Opens an existing database with a raw 32-byte key, such as one your own
    /// code fetched from a key-management service or a hardware security
    /// module. The database must already hold a slot for it (`add_raw_key`).
    pub fn open_raw(path: impl AsRef<Path>, key: &[u8; 32]) -> Result<Vault, Error> {
        let path = path.as_ref();
        let mut head = Vec::new();
        fs::File::open(path)
            .and_then(|f| f.take(SLOT_END as u64).read_to_end(&mut head))
            .map_err(|_| Error::new("database file not found"))?;
        if head.len() < SLOT_END || !head.starts_with(MAGIC) {
            return Err(Error::new("not a Quill database, or it is damaged"));
        }
        Vault::unlock(path, &head, &Secret::Raw(key))
    }

    fn unlock(path: &Path, head: &[u8], secret: &Secret) -> Result<Vault, Error> {
        for index in 0..SLOTS {
            let slot = &head[SLOTS_AT + index * SLOT..SLOTS_AT + (index + 1) * SLOT];
            let kek = match (secret, slot[0]) {
                (Secret::Passphrase(p), 1) => derive(p, &slot[8..8 + SALT])?,
                (Secret::Raw(k), 2) => XChaCha20Poly1305::new_from_slice(&k[..])
                    .map_err(|_| Error::new("bad key"))?,
                _ => continue,
            };
            let Some(key) = unseal_with(&kek, &slot_context(index), &slot[8 + SALT..])
            else {
                continue;
            };
            let key: [u8; 32] = key
                .try_into()
                .map_err(|_| Error::new("not a Quill database, or it is damaged"))?;
            let mut vault = Vault::with_key(path, key)?;
            vault.matched = index;
            for (i, held) in vault.slots.iter_mut().enumerate() {
                held.copy_from_slice(&head[SLOTS_AT + i * SLOT..SLOTS_AT + (i + 1) * SLOT]);
            }
            vault
                .unseal(&head[..PREFIX], &head[PREFIX..START])
                .map_err(|_| Error::new("not a Quill database, or it is damaged"))?;
            return Ok(vault);
        }
        Err(Error::new(match secret {
            Secret::Passphrase(_) => "wrong encryption passphrase",
            Secret::Raw(_) => "wrong encryption key",
        }))
    }

    /// Written aside and renamed, so the file is never seen half created.
    fn create(path: &Path, passphrase: &[u8]) -> Result<Vault, Error> {
        let lock = private(&beside(path, ".lock"))?;
        lock.try_lock()
            .map_err(|_| Error::new("database is already open elsewhere"))?;
        if path.exists() {
            return Err(Error::new("database was just created elsewhere; try again"));
        }
        let file_id = random16();
        let vault = Vault::fresh(path, passphrase)?;
        let temp = beside(path, ".new");
        let mut file = private(&temp)?;
        file.set_len(0).map_err(io)?;
        file.write_all(&initial_image(&vault, &file_id)?)
            .map_err(io)?;
        file.sync_all().map_err(io)?;
        fs::rename(&temp, path).map_err(io)?;
        sync_parent(path)?;
        Ok(vault)
    }

    /// The first bytes of a database file, including the key slots.
    pub(crate) fn header(&self, file_id: &[u8; 16]) -> Result<Vec<u8>, Error> {
        let mut out = [MAGIC.as_slice(), &random16(), file_id].concat();
        let check = self.seal(&out, b"")?;
        out.extend(check);
        out.resize(SLOTS_AT, 0);
        for slot in &self.slots {
            out.extend_from_slice(slot);
        }
        Ok(out)
    }

    /// Returns the file id from a genuine header.
    pub(crate) fn check_header(&self, head: &[u8; START]) -> Result<[u8; 16], Error> {
        let damaged = || Error::new("database file is corrupt; restore it from a backup");
        if !head.starts_with(MAGIC) {
            return Err(damaged());
        }
        self.unseal(&head[..PREFIX], &head[PREFIX..])
            .map_err(|_| damaged())?;
        let mut file_id = [0; 16];
        file_id.copy_from_slice(&head[PREFIX - 16..PREFIX]);
        Ok(file_id)
    }

    /// Runs `change` on a closed database's key slots, then saves them.
    /// `passphrase` must unlock the database.
    fn edit_slots(
        path: &Path,
        passphrase: &[u8],
        change: impl FnOnce(&mut Vault) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let lock = private(&beside(path, ".lock"))?;
        lock.try_lock()
            .map_err(|_| Error::new("database is open; close it first"))?;
        let mut vault = Vault::open(path, passphrase)?;
        let before = vault.slots;
        let file = private(path)?;
        let mut head = [0u8; START];
        crate::disk::read_exact_at(&file, &mut head, 0)?;
        vault.check_header(&head)?;
        change(&mut vault)?;
        // One slot at a time, each inside one disk sector.
        for (i, slot) in vault.slots.iter().enumerate() {
            if *slot != before[i] {
                crate::disk::write_all_at(&file, slot, (SLOTS_AT + i * SLOT) as u64)?;
                crate::disk::sync_data(&file)?;
            }
        }
        Ok(())
    }

    /// Replaces the passphrase `old` with `new`. The data is not rewritten, so
    /// this is instant. The database must be closed.
    pub fn change_passphrase(path: impl AsRef<Path>, old: &[u8], new: &[u8]) -> Result<(), Error> {
        check_length(new)?;
        Vault::edit_slots(path.as_ref(), old, |vault| {
            let at = vault.matched;
            vault.fill_slot(at, new)
        })
    }

    /// Adds a second way in: returns a random recovery key to print and lock
    /// away. It opens the database like a passphrase. The database must be closed.
    pub fn add_recovery_key(path: impl AsRef<Path>, passphrase: &[u8]) -> Result<String, Error> {
        let mut raw = [0u8; 32];
        OsRng.fill_bytes(&mut raw);
        let hex: String = raw.iter().map(|b| format!("{b:02x}")).collect();
        let recovery = format!("quill-recovery-{hex}");
        Vault::edit_slots(path.as_ref(), passphrase, |vault| {
            let free = vault
                .slots
                .iter()
                .position(|s| s[0] == 0)
                .ok_or_else(|| Error::new("all eight key slots are in use"))?;
            vault.fill_slot(free, recovery.as_bytes())
        })?;
        Ok(recovery)
    }

    /// Adds a slot opened by a raw 32-byte key (no passphrase stretching), for
    /// keys that live in a key-management service or a hardware module. The
    /// key must be random and secret. The database must be closed.
    pub fn add_raw_key(path: impl AsRef<Path>, passphrase: &[u8], key: &[u8; 32]) -> Result<(), Error> {
        Vault::edit_slots(path.as_ref(), passphrase, |vault| {
            let free = vault
                .slots
                .iter()
                .position(|s| s[0] == 0)
                .ok_or_else(|| Error::new("all eight key slots are in use"))?;
            let kek = XChaCha20Poly1305::new_from_slice(&key[..]).map_err(|_| Error::new("bad key"))?;
            let sealed = seal_with(&kek, &slot_context(free), &vault.key)?;
            let mut slot = [0u8; SLOT];
            slot[0] = 2;
            slot[8 + SALT..].copy_from_slice(&sealed);
            vault.slots[free] = slot;
            Ok(())
        })
    }

    /// Removes the slot that `secret` (an old passphrase or a recovery key)
    /// opens. `passphrase` must be a different, working one. The database must
    /// be closed.
    pub fn revoke_key(path: impl AsRef<Path>, passphrase: &[u8], secret: &[u8]) -> Result<(), Error> {
        let target = Vault::open(path.as_ref(), secret)?.matched;
        Vault::edit_slots(path.as_ref(), passphrase, |vault| {
            if vault.matched == target {
                return Err(Error::new("cannot remove the key you are using"));
            }
            vault.slots[target] = [0; SLOT];
            Ok(())
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns `nonce || ciphertext || tag`. `context` must match to unseal.
    pub fn seal(&self, context: &[u8], plain: &[u8]) -> Result<Vec<u8>, Error> {
        let nonce = XChaCha20Poly1305::generate_nonce(&mut OsRng);
        let sealed = self
            .cipher
            .encrypt(
                &nonce,
                Payload {
                    msg: plain,
                    aad: context,
                },
            )
            .map_err(|_| Error::new("encryption failed"))?;
        Ok([nonce.as_slice(), &sealed].concat())
    }

    pub fn unseal(&self, context: &[u8], sealed: &[u8]) -> Result<Vec<u8>, Error> {
        let failed = || Error::new("data failed authentication");
        if sealed.len() < NONCE {
            return Err(failed());
        }
        let (nonce, body) = sealed.split_at(NONCE);
        self.cipher
            .decrypt(
                XNonce::from_slice(nonce),
                Payload {
                    msg: body,
                    aad: context,
                },
            )
            .map_err(|_| failed())
    }
}
