//! The storage engine: an LSM tree kept inside one encrypted file.
//!
//! Layout: the header (80 bytes), two superblock slots at 4096 and 8192, then
//! extents: sorted segments, one write-ahead log, and one manifest that lists
//! them. A change is first appended to the log and synced, and also held in
//! memory. When the log fills, that memory is written as a new segment and a new
//! manifest is switched in through the superblock. Extents no longer listed are
//! reused.
use std::collections::btree_map;
use std::collections::VecDeque;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::ops::Bound;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use crate::disk::{crc32, io, read_at, read_exact_at, write_all_at, Reader};
use crate::lang::Kind;
use crate::segment::{
    hash, push_entry, read_entry, Block, Cache, Place, Segment, Source, Writer, INDEX_TAG, NO_ROOM,
};
use crate::vault::{Vault, MAGIC, START};
use crate::Error;

const SLOTS: [u64; 2] = [4096, 8192];
const DATA_START: u64 = 12288;
const FRAME: usize = 8; // length, length checksum
/// Largest single change.
pub(crate) const MAX_RECORD: usize = 1024 * 1024 * 1024;
const MIN_LOG: u64 = 16 * 1024 * 1024;
const MAX_LOG: u64 = 64 * 1024 * 1024;
/// Changes this big skip the log and are written straight out as a segment.
const DIRECT: u64 = 512 * 1024;

pub(crate) const ROW_TAG: u8 = 1;

/// A snapshot of how the database is doing, for monitoring.
#[derive(Debug, Clone, Copy, Default)]
pub struct Stats {
    /// Size of the file on disk.
    pub file_bytes: u64,
    /// Part of the file holding live data.
    pub live_bytes: u64,
    /// Sorted files on disk; fewer is faster to read.
    pub segments: u64,
    /// Recent changes held in memory (and in the log).
    pub pending_entries: u64,
    pub tables: u64,
    pub cache_hits: u64,
    pub cache_misses: u64,
}

/// Changes not yet in a segment. `None` records a removal.
type Visit<'a> = &'a mut dyn FnMut(&[u8], Option<&[u8]>) -> Result<bool, Error>;
type VisitLive<'a> = &'a mut dyn FnMut(&[u8], &[u8]) -> Result<bool, Error>;

pub(crate) type Changes = BTreeMap<Vec<u8>, Option<Vec<u8>>>;

/// Changes to save, either already sorted or in the order they were made (a
/// later entry for the same key wins).
pub(crate) enum Batch {
    Sorted(Changes),
    Listed(Vec<(Vec<u8>, Option<Vec<u8>>)>),
}

impl Batch {
    fn len(&self) -> usize {
        match self {
            Batch::Sorted(m) => m.len(),
            Batch::Listed(l) => l.len(),
        }
    }

    fn each(&self, mut f: impl FnMut(&[u8], Option<&[u8]>) -> bool) {
        match self {
            Batch::Sorted(m) => {
                for (k, v) in m {
                    if !f(k, v.as_deref()) {
                        return;
                    }
                }
            }
            Batch::Listed(l) => {
                for (k, v) in l {
                    if !f(k, v.as_deref()) {
                        return;
                    }
                }
            }
        }
    }

    fn into_sorted(self) -> Changes {
        match self {
            Batch::Sorted(m) => m,
            Batch::Listed(l) => l.into_iter().collect(),
        }
    }
}

const NEW_INDEXES: u32 = 1 << 31;

#[derive(Clone)]
pub(crate) struct Table {
    pub id: u32,
    pub columns: Vec<(String, Kind)>,
    pub next_id: u64,
    pub count: u64,
    pub indexes: Vec<Index>,
}

/// An index over one or more columns, in the order they were named.
#[derive(Clone)]
pub(crate) struct Index {
    pub id: u32,
    pub cols: Vec<usize>,
    pub unique: bool,
}

#[derive(Clone, Default)]
pub(crate) struct Catalog {
    pub tables: BTreeMap<String, Table>,
    last_id: u32,
    /// Names this database's history; copies of it carry the same one.
    pub lineage: [u8; 16],
    /// How many changes have been saved in this history. Only ever grows.
    pub commits: u64,
}

impl Catalog {
    /// An id for a new table or index. Never reused, so old entries stay dead.
    pub fn new_id(&mut self) -> Result<u32, Error> {
        self.last_id = self
            .last_id
            .checked_add(1)
            .ok_or_else(|| Error::new("out of table ids"))?;
        Ok(self.last_id)
    }

    fn live_ids(&self) -> BTreeSet<(u8, u32)> {
        let rows = self.tables.values().map(|t| (ROW_TAG, t.id));
        let indexes = self
            .tables
            .values()
            .flat_map(|t| t.indexes.iter().map(|i| (INDEX_TAG, i.id)));
        rows.chain(indexes).collect()
    }
}

/// Every key starts with a tag and the id of its table or index.
pub(crate) fn prefix(tag: u8, id: u32) -> Vec<u8> {
    let mut key = Vec::with_capacity(24);
    key.push(tag);
    key.extend_from_slice(&id.to_be_bytes());
    key
}

fn owner(key: &[u8]) -> (u8, u32) {
    match key {
        [tag, a, b, c, d, ..] => (*tag, u32::from_be_bytes([*a, *b, *c, *d])),
        _ => (0, 0),
    }
}

/// The smallest key after every key starting with `key`.
pub(crate) fn after(key: &[u8]) -> Vec<u8> {
    let mut out = key.to_vec();
    while let Some(last) = out.pop() {
        if last < 255 {
            out.push(last + 1);
            break;
        }
    }
    out
}

fn corrupt() -> Error {
    Error::new("database file is corrupt; restore it from a backup")
}

// ---- manifest ----

struct Manifest {
    catalog: Catalog,
    segments: Vec<Place>,
    log: Log,
}

/// The write-ahead log's extent. `epoch` changes each time it is emptied.
#[derive(Clone, Copy, Default)]
struct Log {
    offset: u64,
    room: u64,
    epoch: u64,
}

fn put_str(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&(s.len() as u32).to_le_bytes());
    out.extend_from_slice(s.as_bytes());
}

fn encode_manifest(catalog: &Catalog, segments: &[Arc<Segment>], log: Log) -> Vec<u8> {
    let mut out = Vec::new();
    let n = |out: &mut Vec<u8>, n: u32| out.extend_from_slice(&n.to_le_bytes());
    let long = |out: &mut Vec<u8>, n: u64| out.extend_from_slice(&n.to_le_bytes());
    n(&mut out, catalog.last_id);
    out.extend_from_slice(&catalog.lineage);
    long(&mut out, catalog.commits);
    n(&mut out, catalog.tables.len() as u32);
    for (name, t) in &catalog.tables {
        put_str(&mut out, name);
        n(&mut out, t.id);
        long(&mut out, t.next_id);
        long(&mut out, t.count);
        n(&mut out, t.columns.len() as u32);
        for (column, kind) in &t.columns {
            put_str(&mut out, column);
            out.push(*kind as u8);
        }
        // Tables whose indexes all cover one column keep the original layout, so
        // an older Quill can still open the file. The top bit marks the newer
        // layout, used only when a table needs several columns in one index.
        let wide = t.indexes.iter().any(|x| x.cols.len() > 1);
        n(&mut out, t.indexes.len() as u32 | if wide { NEW_INDEXES } else { 0 });
        for index in &t.indexes {
            if wide {
                out.push(index.cols.len() as u8);
            }
            for &column in &index.cols {
                n(&mut out, column as u32);
            }
            n(&mut out, index.id);
            out.push(u8::from(index.unique));
        }
    }
    n(&mut out, segments.len() as u32);
    for s in segments {
        out.extend_from_slice(&s.place.id);
        long(&mut out, s.place.offset);
        long(&mut out, s.place.len);
        n(&mut out, s.place.index_len);
        long(&mut out, s.place.entries);
    }
    long(&mut out, log.offset);
    long(&mut out, log.room);
    long(&mut out, log.epoch);
    // Extensions: (id u16, length u32, bytes). None are written yet. Older
    // versions stop reading before this point, so adding one never breaks them
    // unless its id is REQUIRED_EXTENSION or above, which makes newer-than-known
    // files refuse to open with a clear message instead of misreading them.
    n(&mut out, 0);
    out
}

/// Extension ids from here up must be understood to open the file safely.
const REQUIRED_EXTENSION: u16 = 0x8000;

fn decode_manifest(data: &[u8]) -> Result<Manifest, Error> {
    let mut r = Reader(data);
    let mut catalog = Catalog {
        tables: BTreeMap::new(),
        last_id: r.u32()?,
        lineage: r.array()?,
        commits: r.u64()?,
    };
    for _ in 0..r.u32()? {
        let name = r.str()?;
        let (id, next_id, count) = (r.u32()?, r.u64()?, r.u64()?);
        let mut columns = Vec::new();
        for _ in 0..r.u32()? {
            let column = r.str()?;
            let kind = match r.u8()? {
                0 => Kind::Int,
                1 => Kind::Text,
                2 => Kind::Bool,
                3 => Kind::Real,
                _ => return Err(corrupt()),
            };
            columns.push((column, kind));
        }
        let mut indexes: Vec<Index> = Vec::new();
        let raw = r.u32()?;
        for _ in 0..raw & !NEW_INDEXES {
            let wide = raw & NEW_INDEXES != 0;
            let many = if wide { usize::from(r.u8()?) } else { 1 };
            if many == 0 || many > 8 {
                return Err(corrupt());
            }
            let mut cols = Vec::with_capacity(many);
            for _ in 0..many {
                let column = r.u32()? as usize;
                if column >= columns.len() {
                    return Err(corrupt());
                }
                cols.push(column);
            }
            indexes.push(Index {
                id: r.u32()?,
                cols,
                unique: r.u8()? != 0,
            });
        }
        let table = Table {
            id,
            columns,
            next_id,
            count,
            indexes,
        };
        catalog.tables.insert(name, table);
    }
    let mut segments = Vec::new();
    for _ in 0..r.u32()? {
        segments.push(Place {
            id: r.array()?,
            offset: r.u64()?,
            len: r.u64()?,
            index_len: r.u32()?,
            entries: r.u64()?,
        });
    }
    let log = Log {
        offset: r.u64()?,
        room: r.u64()?,
        epoch: r.u64()?,
    };
    // Files from before extensions existed end here.
    if !r.0.is_empty() {
        for _ in 0..r.u32()? {
            let id = u16::from_le_bytes(r.array()?);
            let len = r.u32()? as usize;
            r.take(len)?;
            if id >= REQUIRED_EXTENSION {
                return Err(Error::new(
                    "this file was made by a newer version of Quill; update Quill to open it",
                ));
            }
        }
    }
    Ok(Manifest {
        catalog,
        segments,
        log,
    })
}

fn context(file_id: &[u8; 16], kind: u8, a: u64, b: u64) -> [u8; 41] {
    let mut out = [0; 41];
    out[..8].copy_from_slice(MAGIC);
    out[8..24].copy_from_slice(file_id);
    out[24] = kind;
    out[25..33].copy_from_slice(&a.to_le_bytes());
    out[33..].copy_from_slice(&b.to_le_bytes());
    out
}

fn framed(sealed: &[u8]) -> Vec<u8> {
    let len = (sealed.len() as u32).to_le_bytes();
    [len.as_slice(), &crc32(&len).to_le_bytes(), sealed].concat()
}

/// The sealed bytes framed at `at`, if a whole frame is there.
fn unframe(data: &[u8], at: usize) -> Option<&[u8]> {
    let header = data.get(at..at.checked_add(FRAME)?)?;
    let word =
        |i: usize| u32::from_le_bytes([header[i], header[i + 1], header[i + 2], header[i + 3]]);
    if crc32(&header[..4]) != word(4) {
        return None;
    }
    data.get(at + FRAME..(at + FRAME).checked_add(word(0) as usize)?)
}

/// The first gap of `size` bytes between the extents in use.
fn gap(used: &mut [(u64, u64)], size: u64) -> u64 {
    used.sort_unstable();
    let mut at = DATA_START;
    for &(offset, len) in used.iter() {
        if offset >= at && offset - at >= size {
            break;
        }
        at = at.max(offset + len);
    }
    at
}

// ---- merged reading ----

/// One sorted source of entries.
enum Cursor<'a> {
    Memory {
        head: Option<(&'a Vec<u8>, &'a Option<Vec<u8>>)>,
        rest: btree_map::Range<'a, Vec<u8>, Option<Vec<u8>>>,
    },
    Disk {
        segment: &'a Segment,
        number: usize,
        block: Option<Arc<Block>>,
        at: usize,
        /// Blocks read ahead, for long sequential scans.
        ahead: Option<VecDeque<Arc<Block>>>,
    },
}

impl<'a> Cursor<'a> {
    fn memory(map: &'a Changes, start: &[u8]) -> Self {
        let mut rest = map.range::<[u8], _>((Bound::Included(start), Bound::Unbounded));
        Cursor::Memory {
            head: rest.next(),
            rest,
        }
    }

    fn disk(source: Source, segment: &'a Segment, start: &[u8]) -> Result<Self, Error> {
        let number = segment.block_for(start);
        let (mut block, mut at) = (None, 0);
        if number < segment.blocks() {
            let found = segment.block(source, number)?;
            at = found.seek(start);
            block = Some(found);
        }
        Ok(Cursor::Disk {
            segment,
            number,
            block,
            at,
            ahead: None,
        })
    }

    /// Reads the whole segment in order, in big steps.
    fn stream(source: Source, segment: &'a Segment) -> Result<Self, Error> {
        let mut ahead: VecDeque<_> = if segment.blocks() > 0 {
            segment.read_run(source, 0)?.into()
        } else {
            VecDeque::new()
        };
        let block = ahead.pop_front();
        Ok(Cursor::Disk {
            segment,
            number: 0,
            block,
            at: 0,
            ahead: Some(ahead),
        })
    }

    fn peek(&self) -> Option<(&[u8], Option<&[u8]>)> {
        match self {
            Cursor::Memory { head, .. } => head.map(|(k, v)| (k.as_slice(), v.as_deref())),
            Cursor::Disk { block, at, .. } => block.as_ref().map(|b| b.entry(*at)),
        }
    }

    fn advance(&mut self, source: Source) -> Result<(), Error> {
        match self {
            Cursor::Memory { head, rest } => *head = rest.next(),
            Cursor::Disk {
                segment,
                number,
                block,
                at,
                ahead,
            } => {
                *at += 1;
                if block.as_ref().is_some_and(|b| *at >= b.len()) {
                    *number += 1;
                    *at = 0;
                    *block = if *number >= segment.blocks() {
                        None
                    } else if let Some(queue) = ahead {
                        if queue.is_empty() {
                            queue.extend(segment.read_run(source, *number)?);
                        }
                        queue.pop_front()
                    } else {
                        Some(segment.block(source, *number)?)
                    };
                }
            }
        }
        Ok(())
    }
}

/// Visits the newest version of every key in `start..end`, in order, including
/// removals. Cursors are newest first. `visit` returns false to stop.
fn merge(
    source: Source,
    mut cursors: Vec<Cursor>,
    end: &[u8],
    visit: Visit,
) -> Result<(), Error> {
    let mut key = Vec::new();
    loop {
        let mut best: Option<(usize, &[u8])> = None;
        for (i, cursor) in cursors.iter().enumerate() {
            if let Some((k, _)) = cursor.peek() {
                if best.is_none_or(|(_, held)| k < held) {
                    best = Some((i, k));
                }
            }
        }
        let Some((winner, found)) = best else {
            return Ok(());
        };
        if !end.is_empty() && found >= end {
            return Ok(());
        }
        key.clear();
        key.extend_from_slice(found);
        let value = cursors[winner].peek().and_then(|e| e.1);
        if !visit(&key, value)? {
            return Ok(());
        }
        for cursor in &mut cursors[winner..] {
            if cursor.peek().is_some_and(|(k, _)| k == key.as_slice()) {
                cursor.advance(source)?;
            }
        }
    }
}

pub(crate) struct Engine {
    file: File,
    vault: Vault,
    file_id: [u8; 16],
    cache: Cache,
    pub catalog: Catalog,
    /// Newest first.
    segments: Vec<Arc<Segment>>,
    memory: Changes,
    generation: u64,
    manifest: (u64, u64),
    log: Log,
    log_len: u64,
    seq: u64,
    /// Changes saved so far; see `Catalog::commits`.
    commits: u64,
    /// Set when the state on disk is unknown; everything is refused.
    pub broken: bool,
}

/// A new, empty database: header, superblocks and an empty manifest.
pub(crate) fn initial_image(vault: &Vault, file_id: &[u8; 16]) -> Result<Vec<u8>, Error> {
    let mut image = vault.header(file_id)?;
    image.resize(DATA_START as usize, 0);
    let log = Log {
        offset: DATA_START + 4096,
        room: MIN_LOG,
        epoch: 1,
    };
    let plain = encode_manifest(
        &Catalog {
            lineage: crate::vault::random16(),
            ..Catalog::default()
        },
        &[],
        log,
    );
    let manifest = framed(&vault.seal(&context(file_id, b'M', 1, 0), &plain)?);
    for (slot, at) in SLOTS.iter().enumerate() {
        let block = superblock(vault, file_id, slot, 1, DATA_START, manifest.len() as u64)?;
        image[*at as usize..*at as usize + block.len()].copy_from_slice(&block);
    }
    image.extend(manifest);
    Ok(image)
}

fn superblock(
    vault: &Vault,
    file_id: &[u8; 16],
    slot: usize,
    generation: u64,
    offset: u64,
    len: u64,
) -> Result<Vec<u8>, Error> {
    let plain = [generation, offset, len].map(u64::to_le_bytes).concat();
    let sealed = vault.seal(&context(file_id, b'S', slot as u64, 0), &plain)?;
    Ok(framed(&sealed))
}

impl Engine {
    /// Opens a database whose header has been checked by the vault.
    pub fn open(vault: &Vault, file: File, cache_bytes: usize) -> Result<Engine, Error> {
        let mut head = [0; START];
        read_exact_at(&file, &mut head, 0)?;
        let file_id = vault.check_header(&head)?;
        let mut newest: Option<(u64, u64, u64)> = None;
        for (slot, at) in SLOTS.iter().enumerate() {
            let mut data = [0; 128];
            read_at(&file, &mut data, *at)?;
            let Some(plain) = unframe(&data, 0)
                .and_then(|s| {
                    vault
                        .unseal(&context(&file_id, b'S', slot as u64, 0), s)
                        .ok()
                })
            else {
                continue;
            };
            let mut r = Reader(&plain);
            let found = (r.u64()?, r.u64()?, r.u64()?);
            if newest.is_none_or(|n| found.0 > n.0) {
                newest = Some(found);
            }
        }
        let (generation, offset, len) = newest.ok_or_else(corrupt)?;
        let total = file.metadata().map_err(io)?.len();
        if offset.checked_add(len).is_none_or(|end| end > total) {
            return Err(corrupt());
        }
        let mut data = vec![0; len as usize];
        read_exact_at(&file, &mut data, offset)?;
        let plain = unframe(&data, 0)
            .and_then(|s| {
                vault
                    .unseal(&context(&file_id, b'M', generation, 0), s)
                    .ok()
            })
            .ok_or_else(corrupt)?;
        let manifest = decode_manifest(&plain)?;
        let mut engine = Engine {
            file,
            vault: vault.clone(),
            file_id,
            cache: Cache::new(cache_bytes),
            catalog: manifest.catalog,
            segments: Vec::new(),
            memory: Changes::new(),
            generation,
            manifest: (offset, len),
            log: manifest.log,
            log_len: 0,
            seq: 0,
            commits: 0,
            broken: false,
        };
        for place in manifest.segments {
            let segment = Segment::open(engine.source(), place)?;
            engine.segments.push(Arc::new(segment));
        }
        engine.commits = engine.catalog.commits;
        engine.replay()?;
        Ok(engine)
    }

    fn source(&self) -> Source<'_> {
        Source {
            file: &self.file,
            vault: &self.vault,
            file_id: &self.file_id,
            cache: &self.cache,
        }
    }

    fn unseal_record<'a>(&self, data: &'a [u8], at: usize, seq: u64) -> Option<(Vec<u8>, &'a [u8])> {
        let sealed = unframe(data, at)?;
        let aad = context(&self.file_id, b'W', self.log.epoch, seq);
        self.vault.unseal(&aad, sealed).ok().map(|p| (p, sealed))
    }

    /// Load the log into memory. An unfinished final record is ignored; damage
    /// with good records after it is fatal.
    fn replay(&mut self) -> Result<(), Error> {
        let total = self.file.metadata().map_err(io)?.len();
        let have = total.saturating_sub(self.log.offset).min(self.log.room);
        let mut data = vec![0; have as usize];
        read_exact_at(&self.file, &mut data, self.log.offset)?;
        let mut at = 0;
        while let Some((plain, sealed)) = self.unseal_record(&data, at, self.seq) {
            self.apply_record(&plain)?;
            at += FRAME + sealed.len();
            self.seq += 1;
            self.commits += 1;
        }
        // A record that follows the bad spot means this was not a torn write.
        // Space never written is all zeros and holds nothing to find.
        let tail_end = data.iter().rposition(|&b| b != 0).map_or(at, |p| p + 1);
        for i in at..tail_end.max(at) {
            if self.unseal_record(&data, i, self.seq + 1).is_some()
                || (i > at && self.unseal_record(&data, i, self.seq).is_some())
            {
                return Err(corrupt());
            }
        }
        self.log_len = at as u64;
        Ok(())
    }

    fn apply_record(&mut self, plain: &[u8]) -> Result<(), Error> {
        let mut r = Reader(plain);
        for _ in 0..r.u32()? {
            let (id, next_id, count) = (r.u32()?, r.u64()?, r.u64()?);
            if let Some(t) = self.catalog.tables.values_mut().find(|t| t.id == id) {
                t.next_id = next_id;
                t.count = count;
            }
        }
        while !r.0.is_empty() {
            let (key, value) = read_entry(&mut r)?;
            self.memory.insert(key.to_vec(), value.map(<[u8]>::to_vec));
        }
        Ok(())
    }

    pub fn stats(&self) -> Stats {
        Stats {
            file_bytes: self.file.metadata().map_or(0, |m| m.len()),
            live_bytes: self.used(),
            segments: self.segments.len() as u64,
            pending_entries: self.memory.len() as u64,
            tables: self.catalog.tables.len() as u64,
            cache_hits: self.cache.hits.load(Ordering::Relaxed),
            cache_misses: self.cache.misses.load(Ordering::Relaxed),
        }
    }

    /// Names the history and counts the changes saved in it.
    pub fn history(&self) -> ([u8; 16], u64) {
        (self.catalog.lineage, self.commits)
    }

    /// A structure change counts as one saved change.
    pub fn count_change(&mut self) {
        self.commits += 1;
    }

    /// Where the log's records are: offset and length used. For tests.
    pub fn log_span(&self) -> (u64, u64) {
        (self.log.offset, self.log_len)
    }

    /// Bytes of the file taken by live data.
    pub fn used(&self) -> u64 {
        self.segments.iter().map(|s| s.place.len).sum::<u64>() + self.log_len
    }

    /// Calls `found` with the current value of `key`, if it has one.
    pub fn get(
        &self,
        pending: Option<&Changes>,
        key: &[u8],
        found: &mut dyn FnMut(&[u8]) -> Result<(), Error>,
    ) -> Result<bool, Error> {
        let held = pending
            .and_then(|p| p.get(key))
            .or_else(|| self.memory.get(key));
        if let Some(value) = held {
            return match value {
                Some(v) => found(v).map(|()| true),
                None => Ok(false),
            };
        }
        let hash = hash(key);
        for segment in &self.segments {
            if !segment.may_hold(hash) {
                continue;
            }
            let number = segment.block_for(key);
            if number >= segment.blocks() {
                continue;
            }
            let block = segment.block(self.source(), number)?;
            let at = block.seek(key);
            if at < block.len() && block.entry(at).0 == key {
                return match block.entry(at).1 {
                    Some(v) => found(v).map(|()| true),
                    None => Ok(false),
                };
            }
        }
        Ok(false)
    }

    /// Visits live entries with `start <= key < end` in order.
    pub fn scan(
        &self,
        pending: Option<&Changes>,
        start: &[u8],
        end: &[u8],
        exact: bool,
        visit: VisitLive,
    ) -> Result<(), Error> {
        // With `exact`, `start` is a whole index value, so filters can skip segments.
        let wanted = exact.then(|| hash(start));
        let mut cursors = Vec::with_capacity(self.segments.len() + 2);
        if let Some(pending) = pending {
            cursors.push(Cursor::memory(pending, start));
        }
        cursors.push(Cursor::memory(&self.memory, start));
        for segment in &self.segments {
            if wanted.is_none_or(|h| segment.may_hold(h)) {
                cursors.push(Cursor::disk(self.source(), segment, start)?);
            }
        }
        merge(self.source(), cursors, end, &mut |k, v| match v {
            Some(v) => visit(k, v),
            None => Ok(true),
        })
    }

    /// Whether an index holds any key starting with `value_prefix` whose full
    /// key is not `own`. Uses the filters, so a new value costs no disk reads.
    pub fn taken(
        &self,
        pending: &Changes,
        value_prefix: &[u8],
        own: &[u8],
    ) -> Result<bool, Error> {
        let end = after(value_prefix);
        let hash = hash(value_prefix);
        let mut cursors = vec![
            Cursor::memory(pending, value_prefix),
            Cursor::memory(&self.memory, value_prefix),
        ];
        for segment in &self.segments {
            if segment.may_hold(hash) {
                cursors.push(Cursor::disk(self.source(), segment, value_prefix)?);
            }
        }
        let mut taken = false;
        merge(self.source(), cursors, &end, &mut |k, v| {
            taken = v.is_some() && k != own;
            Ok(!taken)
        })?;
        Ok(taken)
    }

    /// Makes a set of changes durable, all or nothing.
    pub fn commit(
        &mut self,
        counters: &[(String, u64, u64)],
        changes: Batch,
    ) -> Result<(), Error> {
        let mut plain = Vec::with_capacity(changes.len() * 160 + 64);
        let mut held = Vec::new();
        for (name, next_id, count) in counters {
            if let Some(t) = self.catalog.tables.get(name) {
                held.push((t.id, *next_id, *count));
            }
        }
        plain.extend_from_slice(&(held.len() as u32).to_le_bytes());
        for (id, next_id, count) in &held {
            plain.extend_from_slice(&id.to_le_bytes());
            plain.extend_from_slice(&next_id.to_le_bytes());
            plain.extend_from_slice(&count.to_le_bytes());
        }
        let mut too_big = false;
        changes.each(|key, value| {
            push_entry(&mut plain, key, value);
            too_big = plain.len() > MAX_RECORD;
            !too_big
        });
        if too_big {
            return Err(Error::new("change is too large; use smaller steps"));
        }
        let size = (FRAME + plain.len() + 40) as u64;
        if size > self.log.room - self.log_len && size <= self.log_size() {
            self.flush()?;
        }
        if size <= self.log.room - self.log_len && size < DIRECT {
            let aad = context(&self.file_id, b'W', self.log.epoch, self.seq);
            let record = framed(&self.vault.seal(&aad, &plain)?);
            let at = self.log.offset + self.log_len;
            let written = write_all_at(&self.file, &record, at)
                .and_then(|()| crate::disk::sync_data(&self.file));
            if let Err(e) = written {
                // After a failed sync the disk state is unknown: stop.
                self.broken = true;
                return Err(e);
            }
            self.log_len += record.len() as u64;
            self.seq += 1;
            self.commits += 1;
            for (id, next_id, count) in held {
                if let Some(t) = self.catalog.tables.values_mut().find(|t| t.id == id) {
                    t.next_id = next_id;
                    t.count = count;
                }
            }
            match changes {
                Batch::Sorted(m) => self.memory.extend(m),
                Batch::Listed(l) => self.memory.extend(l),
            }
            Ok(())
        } else {
            // Too big for the log: write it straight out as a segment. The new
            // manifest is then what makes it durable.
            let mut catalog = self.catalog.clone();
            for (name, next_id, count) in counters {
                if let Some(t) = catalog.tables.get_mut(name) {
                    t.next_id = *next_id;
                    t.count = *count;
                }
            }
            self.commits += 1;
            self.checkpoint(catalog, Vec::new(), Some(&changes.into_sorted()))
        }
    }

    fn log_size(&self) -> u64 {
        let data: u64 = self.segments.iter().map(|s| s.place.len).sum();
        data.clamp(MIN_LOG, MAX_LOG)
    }

    fn extents(&self) -> Vec<(u64, u64)> {
        let mut used = vec![self.manifest, (self.log.offset, self.log.room)];
        used.extend(self.segments.iter().map(|s| (s.place.offset, s.place.len)));
        used
    }

    /// Writes a segment holding what `fill` adds, in free space if it fits.
    fn write_segment(
        &self,
        also: &[(u64, u64)],
        expected: u64,
        bytes: u64,
        fill: &dyn Fn(&mut Writer) -> Result<(), Error>,
    ) -> Result<Option<Segment>, Error> {
        let mut used = self.extents();
        used.extend_from_slice(also);
        let room = bytes + bytes / 4 + (1 << 20);
        let at = gap(&mut used, room);
        let end = used.iter().map(|e| e.0 + e.1).fold(DATA_START, u64::max);
        let mut writer = Writer::new(self.source(), at, (at < end).then_some(room), expected);
        match fill(&mut writer).and_then(|()| writer.finish()) {
            Err(e) if e.0 == NO_ROOM => {
                let mut writer = Writer::new(self.source(), end, None, expected);
                fill(&mut writer)?;
                writer.finish()
            }
            done => done,
        }
    }

    /// Writes a new manifest and switches to it.
    fn publish(
        &mut self,
        catalog: Catalog,
        segments: Vec<Arc<Segment>>,
        log: Log,
    ) -> Result<(), Error> {
        let generation = self.generation + 1;
        let mut catalog = catalog;
        catalog.commits = self.commits;
        let plain = encode_manifest(&catalog, &segments, log);
        let aad = context(&self.file_id, b'M', generation, 0);
        let record = framed(&self.vault.seal(&aad, &plain)?);
        let len = record.len() as u64;
        let mut used = self.extents();
        used.extend(segments.iter().map(|s| (s.place.offset, s.place.len)));
        used.push((log.offset, log.room));
        let at = gap(&mut used, len);
        write_all_at(&self.file, &record, at)?;
        crate::disk::sync_data(&self.file)?;
        // Slots take turns, so the other one still points at the previous
        // manifest, which has not been touched, if this write is torn.
        let slot = (generation % 2) as usize;
        let block = superblock(&self.vault, &self.file_id, slot, generation, at, len)?;
        let written = write_all_at(&self.file, &block, SLOTS[slot])
            .and_then(|()| crate::disk::sync_data(&self.file));
        if let Err(e) = written {
            self.broken = true;
            return Err(e);
        }
        self.catalog = catalog;
        self.segments = segments;
        self.generation = generation;
        self.manifest = (at, len);
        self.log = log;
        // Give back free space at the end of the file.
        let end = self
            .extents()
            .iter()
            .map(|e| e.0 + e.1)
            .fold(DATA_START, u64::max);
        if self.file.metadata().is_ok_and(|m| m.len() > end) {
            let _ = self.file.set_len(end);
        }
        Ok(())
    }

    /// Moves everything in memory (and `changes`) into a segment, empties the
    /// log and records `catalog`. `extra` segments are added as newest.
    pub fn checkpoint(
        &mut self,
        catalog: Catalog,
        extra: Vec<Arc<Segment>>,
        changes: Option<&Changes>,
    ) -> Result<(), Error> {
        let mut also: Vec<(u64, u64)> = extra
            .iter()
            .map(|s| (s.place.offset, s.place.len))
            .collect();
        let count = self.memory.len() + changes.map_or(0, BTreeMap::len);
        let bytes: usize = self
            .memory
            .iter()
            .chain(changes.into_iter().flatten())
            .map(|(k, v)| 16 + k.len() + v.as_ref().map_or(0, Vec::len))
            .sum();
        let empty = Changes::new();
        let changes = changes.unwrap_or(&empty);
        let oldest = self.segments.is_empty();
        let live = catalog.live_ids();
        let flushed = self.write_segment(&also, count as u64, bytes as u64, &|writer| {
            let cursors = vec![
                Cursor::memory(changes, &[]),
                Cursor::memory(&self.memory, &[]),
            ];
            merge(self.source(), cursors, &[], &mut |k, v| {
                if live.contains(&owner(k)) && (v.is_some() || !oldest) {
                    writer.add(k, v)?;
                }
                Ok(true)
            })
        })?;
        let mut segments = extra;
        if let Some(s) = flushed {
            also.push((s.place.offset, s.place.len));
            segments.push(Arc::new(s));
        }
        segments.extend(self.segments.iter().cloned());
        let room = {
            let data: u64 = segments.iter().map(|s| s.place.len).sum();
            data.clamp(MIN_LOG, MAX_LOG)
        };
        // The old log is dead once the manifest switches, so its space can be
        // reused. Nothing is written to the new log until then.
        let mut used = vec![self.manifest];
        used.extend(segments.iter().map(|s| (s.place.offset, s.place.len)));
        let log = Log {
            offset: gap(&mut used, room),
            room,
            epoch: self.log.epoch + 1,
        };
        self.publish(catalog, segments, log)?;
        self.memory.clear();
        self.log_len = 0;
        self.seq = 0;
        Ok(())
    }

    /// Flush, then merge segments if enough similar ones have piled up.
    fn flush(&mut self) -> Result<(), Error> {
        self.checkpoint(self.catalog.clone(), Vec::new(), None)?;
        self.compact()
    }

    /// How many of the newest segments should become one.
    fn due(&self) -> usize {
        let mut total = 0;
        let mut n = 0;
        for s in &self.segments {
            if n > 0 && s.place.len > total * 2 {
                break;
            }
            total += s.place.len;
            n += 1;
        }
        match n {
            n if n >= 4 => n,
            _ if self.segments.len() >= 8 => 4,
            _ => 0,
        }
    }

    pub fn compact(&mut self) -> Result<(), Error> {
        loop {
            let n = self.due();
            if n == 0 {
                return Ok(());
            }
            let picked = &self.segments[..n];
            let entries = picked.iter().map(|s| s.place.entries).sum();
            let bytes = picked.iter().map(|s| s.place.len).sum();
            let oldest = n == self.segments.len();
            let live = self.catalog.live_ids();
            let merged = self.write_segment(&[], entries, bytes, &|writer| {
                let cursors = picked
                    .iter()
                    .map(|s| Cursor::stream(self.source(), s))
                    .collect::<Result<Vec<_>, _>>()?;
                merge(self.source(), cursors, &[], &mut |k, v| {
                    if live.contains(&owner(k)) && (v.is_some() || !oldest) {
                        writer.add(k, v)?;
                    }
                    Ok(true)
                })
            })?;
            let mut segments: Vec<Arc<Segment>> = merged.map(Arc::new).into_iter().collect();
            segments.extend_from_slice(&self.segments[n..]);
            self.publish(self.catalog.clone(), segments, self.log)?;
        }
    }

    /// Writes sorted `keys` with empty values as a segment not yet listed.
    pub fn write_keys(
        &self,
        also: &[Arc<Segment>],
        keys: &[Vec<u8>],
    ) -> Result<Option<Arc<Segment>>, Error> {
        let taken: Vec<(u64, u64)> = also.iter().map(|s| (s.place.offset, s.place.len)).collect();
        let bytes: usize = keys.iter().map(|k| 16 + k.len()).sum();
        let written = self.write_segment(&taken, keys.len() as u64, bytes as u64, &|writer| {
            keys.iter().try_for_each(|k| writer.add(k, Some(&[])))
        })?;
        Ok(written.map(Arc::new))
    }

    /// Visits the keys of segments that are not listed yet, in order.
    pub fn scan_unlisted(
        &self,
        segments: &[Arc<Segment>],
        visit: &mut dyn FnMut(&[u8]) -> Result<bool, Error>,
    ) -> Result<(), Error> {
        let cursors = segments
            .iter()
            .map(|s| Cursor::stream(self.source(), s))
            .collect::<Result<Vec<_>, _>>()?;
        merge(self.source(), cursors, &[], &mut |k, _| visit(k))
    }

    /// Writes the live data, and nothing else, as a database in `out`.
    pub fn copy_to(&self, out: File, vault: &Vault) -> Result<(), Error> {
        let file_id = crate::vault::random16();
        let image = initial_image(vault, &file_id)?;
        write_all_at(&out, &image, 0)?;
        let mut copy = Engine::open(vault, out, 0)?;
        let entries = self.memory.len() as u64
            + self.segments.iter().map(|s| s.place.entries).sum::<u64>();
        let live = self.catalog.live_ids();
        let written = copy.write_segment(&[], entries, self.used(), &|writer| {
            let mut cursors = vec![Cursor::memory(&self.memory, &[])];
            for s in &self.segments {
                cursors.push(Cursor::stream(self.source(), s)?);
            }
            merge(self.source(), cursors, &[], &mut |k, v| {
                if v.is_some() && live.contains(&owner(k)) {
                    writer.add(k, v)?;
                }
                Ok(true)
            })
        })?;
        let extra = written.map(Arc::new).into_iter().collect();
        copy.commits = self.commits;
        copy.checkpoint(self.catalog.clone(), extra, None)?;
        copy.file.sync_all().map_err(io)
    }
}

#[cfg(test)]
mod compat {
    use super::*;

    /// The catalog reader exactly as released in v0.1.0. Kept here so a change to
    /// the file layout cannot quietly make new files unreadable by it.
    type Found = Vec<(String, Vec<(u32, u32, bool)>)>;

    fn read_as_v010(data: &[u8]) -> Result<Found, Error> {
        let mut r = Reader(data);
        r.u32()?;
        r.array::<16>()?;
        r.u64()?;
        let mut tables = Vec::new();
        for _ in 0..r.u32()? {
            let name = r.str()?;
            r.u32()?;
            r.u64()?;
            r.u64()?;
            for _ in 0..r.u32()? {
                r.str()?;
                r.u8()?;
            }
            let mut found = Vec::new();
            for _ in 0..r.u32()? {
                found.push((r.u32()?, r.u32()?, r.u8()? != 0));
            }
            tables.push((name, found));
        }
        for _ in 0..r.u32()? {
            r.array::<16>()?;
            r.u64()?;
            r.u64()?;
            r.u32()?;
            r.u64()?;
        }
        r.u64()?;
        r.u64()?;
        r.u64()?;
        Ok(tables)
    }

    fn catalog(wide: bool) -> Catalog {
        let mut c = Catalog::default();
        let mut t = Table {
            id: 1,
            columns: vec![("a".into(), Kind::Int), ("b".into(), Kind::Text)],
            next_id: 5,
            count: 4,
            indexes: vec![Index { id: 2, cols: vec![1], unique: true }],
        };
        if wide {
            t.indexes.push(Index { id: 3, cols: vec![0, 1], unique: false });
        }
        c.tables.insert("t".into(), t);
        c
    }

    #[test]
    fn files_without_new_features_stay_readable_by_v010() {
        let log = Log { offset: 1, room: 2, epoch: 3 };
        let plain = encode_manifest(&catalog(false), &[], log);
        let tables = read_as_v010(&plain).unwrap();
        assert_eq!(tables, vec![("t".to_string(), vec![(1, 2, true)])]);
        // And this version reads it back.
        let back = decode_manifest(&plain).unwrap();
        assert_eq!(back.catalog.tables["t"].indexes.len(), 1);
    }

    #[test]
    fn several_column_indexes_round_trip() {
        let log = Log { offset: 1, room: 2, epoch: 3 };
        let plain = encode_manifest(&catalog(true), &[], log);
        let back = decode_manifest(&plain).unwrap();
        assert_eq!(back.catalog.tables["t"].indexes[1].cols, vec![0, 1]);
    }

    #[test]
    fn files_needing_a_newer_quill_are_refused_plainly() {
        let log = Log { offset: 1, room: 2, epoch: 3 };
        let mut plain = encode_manifest(&catalog(false), &[], log);
        plain.truncate(plain.len() - 4);
        plain.extend_from_slice(&1u32.to_le_bytes());
        plain.extend_from_slice(&REQUIRED_EXTENSION.to_le_bytes());
        plain.extend_from_slice(&0u32.to_le_bytes());
        assert!(decode_manifest(&plain)
            .err()
            .unwrap()
            .to_string()
            .contains("newer version"));
        // An optional extension is skipped.
        let n = plain.len();
        plain[n - 6..n - 4].copy_from_slice(&7u16.to_le_bytes());
        assert!(decode_manifest(&plain).is_ok());
    }
}
