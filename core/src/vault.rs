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
pub(crate) const MAGIC: &[u8; 8] = b"QUILL004";
/// Magic, salt, random file id.
pub(crate) const PREFIX: usize = 40;
/// The prefix followed by its authentication.
pub(crate) const START: usize = PREFIX + NONCE + 16;
const SALT: usize = 16;
const NONCE: usize = 24;

#[derive(Clone)]
pub struct Vault {
    cipher: XChaCha20Poly1305,
    path: PathBuf,
    salt: [u8; SALT],
}

pub(crate) fn random16() -> [u8; 16] {
    let mut out = [0; 16];
    OsRng.fill_bytes(&mut out);
    out
}

fn derive(passphrase: &[u8], salt: [u8; SALT], path: &Path) -> Result<Vault, Error> {
    let mut key = [0u8; 32];
    Argon2::default()
        .hash_password_into(passphrase, &salt, &mut key)
        .map_err(|_| Error::new("key derivation failed"))?;
    let cipher = XChaCha20Poly1305::new_from_slice(&key).map_err(|_| Error::new("bad key"))?;
    Ok(Vault {
        cipher,
        path: path.to_path_buf(),
        salt,
    })
}

impl Vault {
    /// Unlocks the database file at `path`, creating it if it does not exist.
    pub fn open(path: impl AsRef<Path>, passphrase: &[u8]) -> Result<Vault, Error> {
        let path = path.as_ref();
        if passphrase.len() < MIN_PASSPHRASE {
            return Err(Error::new("encryption passphrase needs at least 16 bytes"));
        }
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
            .and_then(|f| f.take(START as u64).read_to_end(&mut head))
            .map_err(io)?;
        if head.len() < START || !head.starts_with(MAGIC) {
            return Err(Error::new("not a Quill database, or it is damaged"));
        }
        let mut salt = [0; SALT];
        salt.copy_from_slice(&head[MAGIC.len()..MAGIC.len() + SALT]);
        let vault = derive(passphrase, salt, path)?;
        vault
            .unseal(&head[..PREFIX], &head[PREFIX..])
            .map_err(|_| Error::new("wrong encryption passphrase"))?;
        Ok(vault)
    }

    /// A vault with a new random salt, for a copy that opens with `passphrase`.
    pub(crate) fn fresh(path: &Path, passphrase: &[u8]) -> Result<Vault, Error> {
        if passphrase.len() < MIN_PASSPHRASE {
            return Err(Error::new("encryption passphrase needs at least 16 bytes"));
        }
        derive(passphrase, random16(), path)
    }

    /// Written aside and renamed, so the file is never seen half created.
    fn create(path: &Path, passphrase: &[u8]) -> Result<Vault, Error> {
        let lock = private(&beside(path, ".lock"))?;
        lock.try_lock()
            .map_err(|_| Error::new("database is already open elsewhere"))?;
        if path.exists() {
            return Err(Error::new("database was just created elsewhere; try again"));
        }
        let vault = derive(passphrase, random16(), path)?;
        let temp = beside(path, ".new");
        let mut file = private(&temp)?;
        file.set_len(0).map_err(io)?;
        file.write_all(&initial_image(&vault, &random16())?)
            .map_err(io)?;
        file.sync_all().map_err(io)?;
        fs::rename(&temp, path).map_err(io)?;
        sync_parent(path)?;
        Ok(vault)
    }

    /// The first bytes of a database file.
    pub(crate) fn header(&self, file_id: &[u8; 16]) -> Result<Vec<u8>, Error> {
        let mut out = [MAGIC.as_slice(), &self.salt, file_id].concat();
        let check = self.seal(&out, b"")?;
        out.extend(check);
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
