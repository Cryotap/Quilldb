//! Sorted, immutable, encrypted runs of entries inside the database file.
//! A segment is a series of small blocks followed by one index block that
//! holds each block's last key and a bloom filter.
use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::disk::{read_exact_at, write_all_at, Reader};
use crate::vault::{random16, Vault, MAGIC};
use crate::Error;

const BLOCK: usize = 4096;
const TOMBSTONE: u32 = u32::MAX;
const HASHES: u64 = 7;

/// Index keys end in an 8 byte row id. The filter covers the part before it,
/// so "is this value taken?" can skip segments too.
pub(crate) const INDEX_TAG: u8 = 2;

fn filtered(key: &[u8]) -> &[u8] {
    if key.first() == Some(&INDEX_TAG) && key.len() > 8 {
        &key[..key.len() - 8]
    } else {
        key
    }
}

pub(crate) fn hash(key: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in key {
        h = (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3);
    }
    h ^= h >> 32;
    h = h.wrapping_mul(0xd6e8_feb8_6659_fd93);
    h ^ (h >> 32)
}

/// All bits for one key sit in one 64 byte line, so a check is one cache miss.
/// The number of lines is a power of two, which keeps this free of divisions.
fn bits(hash: u64, size: usize) -> impl Iterator<Item = usize> {
    let lines = (size / 512).max(1);
    let line = ((hash >> 20) as usize & (lines - 1)) * 512;
    let step = hash.rotate_left(32) | 1;
    (0..HASHES).map(move |i| line + (hash.wrapping_add(i.wrapping_mul(step)) & 511) as usize)
}

fn context(file_id: &[u8; 16], kind: u8, id: &[u8; 16], at: u64) -> [u8; 49] {
    let mut out = [0; 49];
    out[..8].copy_from_slice(MAGIC);
    out[8..24].copy_from_slice(file_id);
    out[24] = kind;
    out[25..41].copy_from_slice(id);
    out[41..].copy_from_slice(&at.to_le_bytes());
    out
}

/// Appends one entry. `None` records a removal.
pub(crate) fn push_entry(out: &mut Vec<u8>, key: &[u8], value: Option<&[u8]>) {
    out.extend_from_slice(&(key.len() as u32).to_le_bytes());
    let len = value.map_or(TOMBSTONE, |v| v.len() as u32);
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(key);
    out.extend_from_slice(value.unwrap_or_default());
}

pub(crate) type Entry<'a> = (&'a [u8], Option<&'a [u8]>);

pub(crate) fn read_entry<'a>(reader: &mut Reader<'a>) -> Result<Entry<'a>, Error> {
    let key = reader.u32()?;
    let value = reader.u32()?;
    let key = reader.take(key as usize)?;
    let value = match value {
        TOMBSTONE => None,
        n => Some(reader.take(n as usize)?),
    };
    Ok((key, value))
}

/// Where one entry's key and value sit in a block's data.
#[derive(Clone, Copy)]
struct Span {
    key: u32,
    key_end: u32,
    value_end: u32,
    live: bool,
}

/// A decrypted block.
pub(crate) struct Block {
    data: Vec<u8>,
    spans: Vec<Span>,
}

impl Block {
    fn parse(data: Vec<u8>) -> Result<Block, Error> {
        let mut spans = Vec::with_capacity(64);
        let mut reader = Reader(&data);
        while !reader.0.is_empty() {
            let at = data.len() - reader.0.len();
            let (key, value) = read_entry(&mut reader)?;
            let key_end = at + 8 + key.len();
            spans.push(Span {
                key: (at + 8) as u32,
                key_end: key_end as u32,
                value_end: (key_end + value.map_or(0, <[u8]>::len)) as u32,
                live: value.is_some(),
            });
        }
        Ok(Block { data, spans })
    }

    pub fn len(&self) -> usize {
        self.spans.len()
    }

    pub fn key(&self, i: usize) -> &[u8] {
        let s = self.spans[i];
        &self.data[s.key as usize..s.key_end as usize]
    }

    pub fn entry(&self, i: usize) -> Entry<'_> {
        let s = self.spans[i];
        let value = s
            .live
            .then(|| &self.data[s.key_end as usize..s.value_end as usize]);
        (&self.data[s.key as usize..s.key_end as usize], value)
    }

    /// Position of the first entry whose key is at least `key`.
    pub fn seek(&self, key: &[u8]) -> usize {
        let (mut low, mut high) = (0, self.len());
        while low < high {
            let mid = (low + high) / 2;
            if self.key(mid) < key {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        low
    }

    fn cost(&self) -> usize {
        self.data.len() + self.spans.len() * 16 + 96
    }
}

const SHARDS: usize = 16;

#[derive(Default)]
struct Shard {
    blocks: HashMap<(u64, u64), (Arc<Block>, bool)>,
    order: VecDeque<(u64, u64)>,
    used: usize,
}

/// Recently read blocks, so hot data is decrypted once.
pub(crate) struct Cache {
    shards: Vec<Mutex<Shard>>,
    room: usize,
    pub hits: AtomicU64,
    pub misses: AtomicU64,
}

impl Cache {
    pub fn new(bytes: usize) -> Cache {
        Cache {
            shards: (0..SHARDS).map(|_| Mutex::default()).collect(),
            room: bytes / SHARDS,
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
        }
    }

    fn shard(&self, key: (u64, u64)) -> &Mutex<Shard> {
        let mix = (key.0 ^ key.1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        &self.shards[(mix >> 60) as usize % SHARDS]
    }

    fn get(&self, key: (u64, u64)) -> Option<Arc<Block>> {
        let mut shard = self.shard(key).lock().ok()?;
        let found = shard.blocks.get_mut(&key)?;
        found.1 = true;
        Some(found.0.clone())
    }

    fn insert(&self, key: (u64, u64), block: Arc<Block>) {
        let Ok(mut shard) = self.shard(key).lock() else {
            return;
        };
        let cost = block.cost();
        if cost > self.room {
            return;
        }
        while shard.used + cost > self.room {
            let Some(old) = shard.order.pop_front() else {
                break;
            };
            match shard.blocks.get_mut(&old) {
                // Used since it was last considered: give it another round.
                Some(entry) if entry.1 => {
                    entry.1 = false;
                    shard.order.push_back(old);
                }
                Some(_) => {
                    if let Some((gone, _)) = shard.blocks.remove(&old) {
                        shard.used -= gone.cost();
                    }
                }
                None => {}
            }
        }
        if shard.blocks.insert(key, (block, false)).is_none() {
            shard.used += cost;
            shard.order.push_back(key);
        }
    }
}

struct BlockRef {
    last: Vec<u8>,
    at: u64,
    len: u32,
}

/// Where a segment lives; this is what the manifest records.
#[derive(Clone, Copy)]
pub(crate) struct Place {
    pub id: [u8; 16],
    pub offset: u64,
    pub len: u64,
    pub index_len: u32,
    pub entries: u64,
}

pub(crate) struct Segment {
    pub place: Place,
    number: u64,
    blocks: Vec<BlockRef>,
    bloom: Vec<u8>,
}

fn next_number() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// What is needed to read blocks.
#[derive(Clone, Copy)]
pub(crate) struct Source<'a> {
    pub file: &'a File,
    pub vault: &'a Vault,
    pub file_id: &'a [u8; 16],
    pub cache: &'a Cache,
}

fn damaged() -> Error {
    Error::new("database file is corrupt; restore it from a backup")
}

impl Segment {
    pub fn open(source: Source, place: Place) -> Result<Segment, Error> {
        let index_at = place
            .len
            .checked_sub(u64::from(place.index_len))
            .ok_or_else(damaged)?;
        let mut sealed = vec![0; place.index_len as usize];
        read_exact_at(source.file, &mut sealed, place.offset + index_at)?;
        let plain = source
            .vault
            .unseal(&context(source.file_id, b'I', &place.id, 0), &sealed)
            .map_err(|_| damaged())?;
        let mut reader = Reader(&plain);
        let size = reader.u32()? as usize;
        let bloom = reader.take(size)?.to_vec();
        let mut blocks = Vec::new();
        while !reader.0.is_empty() {
            let size = reader.u32()? as usize;
            let last = reader.take(size)?.to_vec();
            let at = reader.u64()?;
            let len = reader.u32()?;
            blocks.push(BlockRef { last, at, len });
        }
        Ok(Segment {
            place,
            number: next_number(),
            blocks,
            bloom,
        })
    }

    pub fn may_hold(&self, hash: u64) -> bool {
        self.bloom.len() >= 64 && self.bloom.len().is_power_of_two()
            && bits(hash, self.bloom.len() * 8).all(|b| self.bloom[b / 8] & (1 << (b % 8)) != 0)
    }

    pub fn blocks(&self) -> usize {
        self.blocks.len()
    }

    /// The first block that can hold keys at least `key`.
    pub fn block_for(&self, key: &[u8]) -> usize {
        self.blocks.partition_point(|b| b.last.as_slice() < key)
    }

    /// Reads blocks `i..` in one go (about 256 KiB), without touching the cache.
    /// For long sequential reads such as merging.
    pub fn read_run(&self, source: Source, i: usize) -> Result<Vec<Arc<Block>>, Error> {
        let first = &self.blocks[i];
        let mut end = i;
        while end < self.blocks.len()
            && (self.blocks[end].at + u64::from(self.blocks[end].len) - first.at) <= 256 * 1024
        {
            end += 1;
        }
        end = end.max(i + 1);
        let last = &self.blocks[end - 1];
        let mut sealed = vec![0; (last.at + u64::from(last.len) - first.at) as usize];
        read_exact_at(source.file, &mut sealed, self.place.offset + first.at)?;
        let mut out = Vec::with_capacity(end - i);
        for b in &self.blocks[i..end] {
            let from = (b.at - first.at) as usize;
            let plain = source
                .vault
                .unseal(
                    &context(source.file_id, b'B', &self.place.id, b.at),
                    &sealed[from..from + b.len as usize],
                )
                .map_err(|_| damaged())?;
            out.push(Arc::new(Block::parse(plain)?));
        }
        Ok(out)
    }

    pub fn block(&self, source: Source, i: usize) -> Result<Arc<Block>, Error> {
        let at = &self.blocks[i];
        let key = (self.number, at.at);
        if let Some(found) = source.cache.get(key) {
            source.cache.hits.fetch_add(1, Ordering::Relaxed);
            return Ok(found);
        }
        source.cache.misses.fetch_add(1, Ordering::Relaxed);
        let mut sealed = vec![0; at.len as usize];
        read_exact_at(source.file, &mut sealed, self.place.offset + at.at)?;
        let plain = source
            .vault
            .unseal(
                &context(source.file_id, b'B', &self.place.id, at.at),
                &sealed,
            )
            .map_err(|_| damaged())?;
        let block = Arc::new(Block::parse(plain)?);
        source.cache.insert(key, block.clone());
        Ok(block)
    }
}

/// Writes a segment from entries given in key order.
pub(crate) struct Writer<'a> {
    source: Source<'a>,
    id: [u8; 16],
    offset: u64,
    /// Bytes free at `offset`; `None` when writing past the end of the file.
    room: Option<u64>,
    written: u64,
    out: Vec<u8>,
    block: Vec<u8>,
    last: Vec<u8>,
    blocks: Vec<BlockRef>,
    bloom: Vec<u8>,
    entries: u64,
}

/// The space set aside was too small.
pub(crate) const NO_ROOM: &str = "segment did not fit";

impl<'a> Writer<'a> {
    pub fn new(source: Source<'a>, offset: u64, room: Option<u64>, expected: u64) -> Writer<'a> {
        let size = ((expected.max(1) as usize).saturating_mul(10) / 8 + 64).next_power_of_two();
        Writer {
            source,
            id: random16(),
            offset,
            room,
            written: 0,
            out: Vec::with_capacity(1 << 20),
            block: Vec::with_capacity(BLOCK + 512),
            last: Vec::new(),
            blocks: Vec::new(),
            bloom: vec![0; size.min(1 << 30)],
            entries: 0,
        }
    }

    pub fn add(&mut self, key: &[u8], value: Option<&[u8]>) -> Result<(), Error> {
        let size = 8 + key.len() + value.map_or(0, <[u8]>::len);
        if !self.block.is_empty() && self.block.len() + size > BLOCK {
            self.end_block()?;
        }
        push_entry(&mut self.block, key, value);
        self.last.clear();
        self.last.extend_from_slice(key);
        let size = self.bloom.len() * 8;
        for b in bits(hash(filtered(key)), size) {
            self.bloom[b / 8] |= 1 << (b % 8);
        }
        self.entries += 1;
        Ok(())
    }

    fn emit(&mut self, sealed: &[u8]) -> Result<(), Error> {
        self.out.extend_from_slice(sealed);
        self.written += sealed.len() as u64;
        if self.room.is_some_and(|room| self.written > room) {
            return Err(Error::new(NO_ROOM));
        }
        if self.out.len() >= 1 << 20 {
            self.drain()?;
        }
        Ok(())
    }

    fn drain(&mut self) -> Result<(), Error> {
        let at = self.offset + self.written - self.out.len() as u64;
        write_all_at(self.source.file, &self.out, at)?;
        self.out.clear();
        Ok(())
    }

    fn end_block(&mut self) -> Result<(), Error> {
        let at = self.written;
        let sealed = self.source.vault.seal(
            &context(self.source.file_id, b'B', &self.id, at),
            &self.block,
        )?;
        self.blocks.push(BlockRef {
            last: self.last.clone(),
            at,
            len: sealed.len() as u32,
        });
        self.block.clear();
        self.emit(&sealed)
    }

    /// `None` if no entry was added.
    pub fn finish(mut self) -> Result<Option<Segment>, Error> {
        if self.entries == 0 {
            return Ok(None);
        }
        self.end_block()?;
        let mut index = Vec::new();
        index.extend_from_slice(&(self.bloom.len() as u32).to_le_bytes());
        index.extend_from_slice(&self.bloom);
        for b in &self.blocks {
            index.extend_from_slice(&(b.last.len() as u32).to_le_bytes());
            index.extend_from_slice(&b.last);
            index.extend_from_slice(&b.at.to_le_bytes());
            index.extend_from_slice(&b.len.to_le_bytes());
        }
        let sealed = self
            .source
            .vault
            .seal(&context(self.source.file_id, b'I', &self.id, 0), &index)?;
        let index_len = u32::try_from(sealed.len()).map_err(|_| Error::new("index too large"))?;
        self.emit(&sealed)?;
        self.drain()?;
        Ok(Some(Segment {
            place: Place {
                id: self.id,
                offset: self.offset,
                len: self.written,
                index_len,
                entries: self.entries,
            },
            number: next_number(),
            blocks: self.blocks,
            bloom: self.bloom,
        }))
    }
}
