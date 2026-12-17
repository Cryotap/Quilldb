//! Encryption at rest: Argon2id turns the passphrase into a key, and
//! XChaCha20-Poly1305 encrypts and authenticates everything written to disk.
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use argon2::Argon2;
use chacha20poly1305::aead::{rand_core::RngCore, Aead, AeadCore, KeyInit, OsRng, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};

use crate::store::{io, private, sync_dir};
use crate::Error;

pub const MIN_PASSPHRASE: usize = 16;
const MAGIC: &[u8; 8] = b"QKEY0001";
const SALT: usize = 16;
const NONCE: usize = 24;

#[derive(Clone)]
pub struct Vault {
    cipher: XChaCha20Poly1305,
    dir: PathBuf,
}

pub(crate) fn random16() -> [u8; 16] {
    let mut out = [0; 16];
    OsRng.fill_bytes(&mut out);
    out
}

fn derive(passphrase: &[u8], salt: &[u8], dir: &Path) -> Result<Vault, Error> {
    let mut key = [0u8; 32];
    Argon2::default()
        .hash_password_into(passphrase, salt, &mut key)
        .map_err(|_| Error::new("key derivation failed"))?;
    let cipher = XChaCha20Poly1305::new_from_slice(&key).map_err(|_| Error::new("bad key"))?;
    Ok(Vault {
        cipher,
        dir: dir.to_path_buf(),
    })
}

impl Vault {
    /// Opens the key file in `dir`, creating it for a new database.
    pub fn open(dir: impl AsRef<Path>, passphrase: &[u8]) -> Result<Vault, Error> {
        let dir = dir.as_ref();
        if passphrase.len() < MIN_PASSPHRASE {
            return Err(Error::new("encryption passphrase needs at least 16 bytes"));
        }
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(dir).map_err(io)?;

        let path = dir.join("quill.key");
        match fs::read(&path) {
            Ok(data) => {
                if data.len() < MAGIC.len() + SALT || !data.starts_with(MAGIC) {
                    return Err(Error::new("key file is damaged; restore it from a backup"));
                }
                let (salt, check) = data[MAGIC.len()..].split_at(SALT);
                let vault = derive(passphrase, salt, dir)?;
                vault
                    .unseal(MAGIC, check)
                    .map_err(|_| Error::new("wrong encryption passphrase"))?;
                Ok(vault)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // Never invent a new key for data that already exists.
                if dir.join("quill.log").exists() || dir.join("users").exists() {
                    return Err(Error::new("key file is missing; restore it from a backup"));
                }
                let salt = random16();
                let vault = derive(passphrase, &salt, dir)?;
                let mut data = [MAGIC.as_slice(), &salt].concat();
                data.extend(vault.seal(MAGIC, b"")?);
                let temp = dir.join("quill.key.new");
                let mut file = private(&temp)?;
                file.set_len(0).map_err(io)?;
                file.write_all(&data).map_err(io)?;
                file.sync_all().map_err(io)?;
                fs::rename(&temp, &path).map_err(io)?;
                sync_dir(dir)?;
                Ok(vault)
            }
            Err(e) => Err(io(e)),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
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
