//! Small file helpers.
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

use crate::Error;

pub(crate) fn io(e: std::io::Error) -> Error {
    Error::new(format!("storage error: {}", e.kind()))
}

pub(crate) fn private(path: &Path) -> Result<File, Error> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path).map_err(io)
}

/// A companion file, such as `app.quill.lock`.
pub(crate) fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// Makes a rename in the file's folder durable.
pub(crate) fn sync_parent(path: &Path) -> Result<(), Error> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    let parent = parent.unwrap_or(Path::new("."));
    #[cfg(unix)]
    File::open(parent).and_then(|d| d.sync_all()).map_err(io)?;
    let _ = parent;
    Ok(())
}

/// Reads until `buffer` is full or the file ends. Returns the bytes read.
/// Positional, so many readers can share one handle.
pub(crate) fn read_at(file: &File, buffer: &mut [u8], offset: u64) -> Result<usize, Error> {
    let mut done = 0;
    while done < buffer.len() {
        #[cfg(unix)]
        let n = std::os::unix::fs::FileExt::read_at(file, &mut buffer[done..], offset + done as u64);
        #[cfg(windows)]
        let n = std::os::windows::fs::FileExt::seek_read(
            file,
            &mut buffer[done..],
            offset + done as u64,
        );
        match n {
            Ok(0) => break,
            Ok(n) => done += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(io(e)),
        }
    }
    Ok(done)
}

pub(crate) fn read_exact_at(file: &File, buffer: &mut [u8], offset: u64) -> Result<(), Error> {
    if read_at(file, buffer, offset)? != buffer.len() {
        return Err(Error::new(
            "database file is corrupt; restore it from a backup",
        ));
    }
    Ok(())
}

#[cfg(feature = "fault-injection")]
pub mod faults {
    use std::sync::atomic::{AtomicI64, Ordering};
    static LEFT: AtomicI64 = AtomicI64::new(-1);

    /// After `n` more writes or syncs succeed, every later one fails (a write
    /// first lands half of its bytes, like a torn write). `None` turns it off.
    pub fn fail_after(n: Option<u64>) {
        LEFT.store(n.map_or(-1, |n| n as i64), Ordering::SeqCst);
    }

    pub(crate) fn due() -> bool {
        loop {
            let left = LEFT.load(Ordering::SeqCst);
            if left < 0 {
                return false;
            }
            if left == 0 {
                return true;
            }
            if LEFT.compare_exchange(left, left - 1, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
                return false;
            }
        }
    }
}

/// `sync_data`, which the fault tests can make fail.
pub(crate) fn sync_data(file: &File) -> Result<(), Error> {
    #[cfg(feature = "fault-injection")]
    if faults::due() {
        return Err(Error::new("storage error: simulated sync failure"));
    }
    file.sync_data().map_err(io)
}

pub(crate) fn write_all_at(file: &File, buffer: &[u8], offset: u64) -> Result<(), Error> {
    #[cfg(feature = "fault-injection")]
    if faults::due() {
        let half = &buffer[..buffer.len() / 2];
        let _ = write_all_at_raw(file, half, offset);
        return Err(Error::new("storage error: simulated write failure"));
    }
    write_all_at_raw(file, buffer, offset)
}

fn write_all_at_raw(file: &File, buffer: &[u8], offset: u64) -> Result<(), Error> {
    let mut done = 0;
    while done < buffer.len() {
        #[cfg(unix)]
        let n = std::os::unix::fs::FileExt::write_at(file, &buffer[done..], offset + done as u64);
        #[cfg(windows)]
        let n =
            std::os::windows::fs::FileExt::seek_write(file, &buffer[done..], offset + done as u64);
        match n {
            Ok(0) => return Err(Error::new("storage error: write failed")),
            Ok(n) => done += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(io(e)),
        }
    }
    Ok(())
}

/// CRC-32 guards length fields. Records themselves are authenticated.
pub(crate) fn crc32(data: &[u8]) -> u32 {
    static TABLE: [u32; 256] = {
        let mut table = [0u32; 256];
        let mut i = 0;
        while i < 256 {
            let mut c = i as u32;
            let mut k = 0;
            while k < 8 {
                c = if c & 1 == 1 {
                    0xEDB8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
                k += 1;
            }
            table[i] = c;
            i += 1;
        }
        table
    };
    !data.iter().fold(!0u32, |c, &b| {
        TABLE[((c ^ b as u32) & 255) as usize] ^ (c >> 8)
    })
}

/// Reads decrypted structures, refusing anything that runs off the end.
pub(crate) struct Reader<'a>(pub &'a [u8]);

impl<'a> Reader<'a> {
    pub fn take(&mut self, n: usize) -> Result<&'a [u8], Error> {
        if n > self.0.len() {
            return Err(Error::new(
                "database file is corrupt; restore it from a backup",
            ));
        }
        let (head, tail) = self.0.split_at(n);
        self.0 = tail;
        Ok(head)
    }
    pub fn array<const N: usize>(&mut self) -> Result<[u8; N], Error> {
        let mut out = [0; N];
        out.copy_from_slice(self.take(N)?);
        Ok(out)
    }
    pub fn u8(&mut self) -> Result<u8, Error> {
        Ok(self.take(1)?[0])
    }
    pub fn u32(&mut self) -> Result<u32, Error> {
        Ok(u32::from_le_bytes(self.array()?))
    }
    pub fn u64(&mut self) -> Result<u64, Error> {
        Ok(u64::from_le_bytes(self.array()?))
    }
    pub fn str(&mut self) -> Result<String, Error> {
        let n = self.u32()? as usize;
        String::from_utf8(self.take(n)?.to_vec())
            .map_err(|_| Error::new("database file is corrupt; restore it from a backup"))
    }
}
