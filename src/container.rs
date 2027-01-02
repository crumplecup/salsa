//! A database saved as one file of chunks, and restored from it.
//!
//! [`Database::save_segments`] writes one serialization per ingredient, and says how the last state
//! cut each ingredient into chunks (see [`PlannedChunk`]) so that a run of entries nothing changed is
//! not written again; a restore is given the segments and decides which of the entries of a memo
//! ingredient to leave out, since a memo that is not restored is run again when something reads it.
//! What a host has to do to use that is the same for every host, and is here.
//!
//! The file is the bytes of the chunks, written as they are made, and then an index of them and a
//! trailer that says where the index is, so that a file can be written without knowing how long it
//! will be (a save that streams chunks as they ripen needs nothing more of the format):
//!
//! ```text
//! MAGIC | host header | salsa header | chunk | chunk | ... | index | index length | MAGIC
//! ```
//!
//! * What a segment is, as the entries of a map, is cut into chunks where the hash of a key says to
//!   (once a chunk is of a size), so that an entry added or removed moves the cuts near it and not
//!   after it, and a chunk the last state had is still a chunk of this one. A chunk is a run of
//!   entries, as the bytes of the encoding.
//! * What a save has from the last state (the file it was restored from) is its chunk plan: a run of
//!   entries that is a chunk and is as it was is given by [`REUSED_PREFIX`] and a number, and the
//!   chunk is copied from the last file, as is the whole of an ingredient that nothing changed.
//! * A restore reads the index, restores every segment in the order the header says, and builds the
//!   map of each from the chunks it is to have: all of them, or, of a memo ingredient, the ones a
//!   policy asks for. The first chunk of a memo ingredient (the one with the sets that its memos
//!   refer to) is always restored; so is every chunk of what the memos refer to.
//!
//! What was not restored is not in the database, and so is not in what is saved from it: a save
//! after a restore that left chunks out writes the ingredients that changed without them.

use crate::PersistenceExt;
use std::{
    fs::File,
    io::{self, BufWriter, Read as _, Seek as _, SeekFrom, Write as _},
    path::{Path, PathBuf},
    sync::Mutex,
};

use serde::{Deserialize, Serialize};

use crate::{
    Database, PlannedChunk, REUSED_PREFIX, Segment, SegmentHeader, SegmentKind, key_digest,
};

const MAGIC: [u8; 8] = *b"SALSACK3";
/// The length of the index, a hash of it, and the magic again.
const TRAILER: u64 = 24;
/// What a file has of bytes that nothing refers to before a save writes it again whole and not onto the end: more than this, and
/// more than half of what the file has that is in use.
const MIN_DEAD: u64 = 1024 * 1024;

/// A chunk is not cut before it has this many bytes, unless it is the last...
const MIN_CHUNK: usize = 256 * 1024;
/// ...and is cut when it has this many.
const MAX_CHUNK: usize = 4 * 1024 * 1024;
/// Where the key says to cut, one key in this many is where.
const CUT_EVERY: u64 = 8;
/// The key of the entry that begins the sets the memos of an ingredient refer to.

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
struct Span {
    offset: u64,
    len: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Chunk {
    span: Span,
    first_key: String,
    /// How many entries of the map it holds.
    entries: u64,
    /// The digest of their keys (see [`key_digest`]).
    keys: u64,
    /// Whether a restore may leave it out.
    skippable: bool,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
enum Shape {
    /// Not a map: restored as it is.
    Raw,
    /// A map, whose entries are in the chunks.
    Map,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct SegmentIndex {
    index: u32,
    name: String,
    shape: Shape,
    chunks: Vec<Chunk>,
}

impl SegmentIndex {
    fn summary(&self, reused: u64, chunks: u64, chunks_reused: u64, micros: u64) -> IngredientSave {
        IngredientSave {
            name: self.name.clone(),
            bytes: self.chunks.iter().map(|chunk| chunk.span.len).sum(),
            reused,
            table: self
                .chunks
                .iter()
                .filter(|chunk| crate::chunks::is_table_key(&chunk.first_key))
                .map(|chunk| chunk.span.len)
                .sum(),
            chunks,
            chunks_reused,
            micros,
            copied: false,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Index {
    host: Span,
    header: Span,
    segments: Vec<SegmentIndex>,
}

/// What can go wrong with a saved file.
#[derive(Debug)]
pub enum ContainerError {
    Io(io::Error),
    /// What was being written could not be encoded.
    Encode(String),
    /// The file is not one this wrote, or is damaged.
    Format(String),
    Restore(crate::RestoreError),
}

impl std::fmt::Display for ContainerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(f, "{error}"),
            Self::Encode(what) => write!(f, "can't encode {what}"),
            Self::Format(what) => write!(f, "not a saved database: {what}"),
            Self::Restore(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for ContainerError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Restore(error) => Some(error),
            Self::Encode(_) | Self::Format(_) => None,
        }
    }
}

impl From<io::Error> for ContainerError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<rmp_serde::encode::Error> for ContainerError {
    fn from(error: rmp_serde::encode::Error) -> Self {
        Self::Encode(error.to_string())
    }
}

impl From<crate::RestoreError> for ContainerError {
    fn from(error: crate::RestoreError) -> Self {
        Self::Restore(error)
    }
}

fn format_error(what: impl Into<String>) -> ContainerError {
    ContainerError::Format(what.into())
}

/// A chunk, as a restore policy sees it.
#[derive(Clone, Copy, Debug)]
pub struct ChunkInfo<'a> {
    /// The name of the ingredient it is of.
    pub ingredient: &'a str,
    /// Its place among the chunks of the ingredient.
    pub number: usize,
    /// The key of its first entry.
    pub first_key: &'a str,
    pub entries: u64,
    pub bytes: u64,
    /// Whether a restore may leave it out: it is of memos, which are run again.
    pub skippable: bool,
}

/// What a save did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SaveStats {
    /// The size of the file.
    pub bytes: u64,
    /// How much of it this save wrote: all of it if it was made new, and what is new if it was written onto the end of the last.
    pub bytes_written: u64,
    /// How the file was made.
    pub mode: SaveMode,
    pub segments: u64,
    /// Segments of an ingredient that nothing changed: not encoded, but copied.
    pub segments_copied: u64,
    pub chunks: u64,
    /// Chunks that the last state had, copied and not encoded.
    pub chunks_reused: u64,
    /// The bytes of what is not encoded again.
    pub bytes_reused: u64,
    /// What each ingredient came to, in the order they were saved.
    pub ingredients: Vec<IngredientSave>,
    /// Where the time of the save went, in microseconds.
    pub phases: SavePhases,
}

/// How a save made its file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SaveMode {
    /// All of it was written: there was no last file, or so much of it is dead that what is in use is written again.
    #[default]
    Whole,
    /// Written onto the end of the last file, which is the file at the path.
    Appended,
    /// The last file was cloned to the path (a copy that costs nothing where the filesystem shares blocks), and written onto the end.
    Cloned,
}

/// Where the time of a save went: what the parts of it that are not an ingredient took, which says where a save is slow that the
/// ingredients do not.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SavePhases {
    /// Showing the memos that are as they were to be so, before anything is written.
    pub certify: u64,
    /// From asking the database to save to its first ingredient: what it sets up.
    pub before_first: u64,
    /// The ingredients, added up.
    pub ingredients: u64,
    /// Between one ingredient and the next: what the database does to choose and describe each.
    pub between: u64,
    /// From the last ingredient to the database being done: what it tears down.
    pub after_last: u64,
    /// Writing the index and moving the file into place.
    pub finish: u64,
    /// All of it.
    pub total: u64,
}

/// What a save made of one ingredient: where its bytes in the file came from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IngredientSave {
    pub name: String,
    pub bytes: u64,
    /// Of `bytes`, what was copied from the last file.
    pub reused: u64,
    /// Of `bytes`, the chunk with what the memos refer to (the sets), which is always written anew when anything in the
    /// ingredient is.
    pub table: u64,
    pub chunks: u64,
    pub chunks_reused: u64,
    /// How long making the segment took: what the ingredient does to say what it holds, encoding it, and writing it.
    pub micros: u64,
    /// Whether nothing in it changed, and it was taken from the last file whole, without being looked at entry by entry.
    pub copied: bool,
}

/// What a restore did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RestoreStats {
    pub chunks_restored: u64,
    pub chunks_skipped: u64,
    pub bytes_read: u64,
    pub bytes_skipped: u64,
    /// What each ingredient took, in the order they were restored.
    pub ingredients: Vec<IngredientRestore>,
    /// Reading the header and starting the restore, and finishing it (the commit).
    pub start_micros: u64,
    pub commit_micros: u64,
}

/// What a restore made of one ingredient.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IngredientRestore {
    pub name: String,
    pub bytes: u64,
    /// Reading the bytes of its chunks from the file.
    pub read_micros: u64,
    /// Building the entries from them.
    pub decode_micros: u64,
}

/// A file that a database was saved to.
pub struct SavedFile {
    file: Mutex<File>,
    index: Index,
    /// Where the file is, so that a save to the same place can be written onto its end.
    path: PathBuf,
    /// Where the last valid trailer ends. A file is as long as that, or longer if a save that was writing onto it did not finish.
    valid_end: u64,
    /// How long the index is.
    index_length: u64,
}

impl std::fmt::Debug for SavedFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SavedFile")
            .field("segments", &self.index.segments.len())
            .finish()
    }
}

/// A hash of the bytes, to tell an index that is whole from bytes that are not: FNV-1a.
fn hash_of(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

impl SavedFile {
    /// Opens the file, and reads the index of it: the last one that is whole. A save that writes onto the end of a file and does
    /// not finish leaves bytes after the trailer of the save before it, and that save's state is what is read.
    pub fn open(path: &Path) -> Result<Self, ContainerError> {
        let mut file = File::open(path)?;
        let length = file.metadata()?.len();
        if length < MAGIC.len() as u64 + TRAILER {
            return Err(format_error("the file is too short"));
        }
        let mut magic = [0; 8];
        file.read_exact(&mut magic)?;
        if magic != MAGIC {
            return Err(format_error("the file does not begin as one that is saved"));
        }
        let (index, index_start, index_length, valid_end) = match index_ending_at(&mut file, length)
        {
            Some(found) => found,
            None => find_last_index(&mut file, length)?,
        };
        let _ = index_start;
        Ok(Self {
            file: Mutex::new(file),
            index,
            path: path.canonicalize().unwrap_or_else(|_| path.to_owned()),
            valid_end,
            index_length,
        })
    }

    /// What the file has that is in use: its chunks, what the host and the database wrote, and the index.
    fn live_bytes(&self) -> u64 {
        let chunks: u64 = self
            .index
            .segments
            .iter()
            .flat_map(|segment| segment.chunks.iter())
            .map(|chunk| chunk.span.len)
            .sum();
        MAGIC.len() as u64
            + self.index.host.len
            + self.index.header.len
            + chunks
            + self.index_length
            + TRAILER
    }

    /// What the file has that nothing refers to: chunks that a later save wrote again, and the indexes and headers of the saves before.
    pub fn dead_bytes(&self) -> u64 {
        self.valid_end.saturating_sub(self.live_bytes())
    }

    /// Whether a save is better written whole than onto the end of this file: so much of the file is dead that carrying it costs more
    /// than writing what is in use again.
    fn wants_rewriting(&self) -> bool {
        let dead = self.dead_bytes();
        dead > MIN_DEAD && dead > self.live_bytes() / 2
    }

    /// Whether this is the file at `path`.
    fn is_at(&self, path: &Path) -> bool {
        path.canonicalize().is_ok_and(|path| path == self.path)
    }

    fn read(&self, span: Span, into: &mut Vec<u8>) -> io::Result<()> {
        let mut file = self
            .file
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        file.seek(SeekFrom::Start(span.offset))?;
        let start = into.len();
        into.resize(start + span.len as usize, 0);
        file.read_exact(&mut into[start..])
    }

    /// What the host saved with the database (see [`save`]).
    pub fn host(&self) -> Result<Vec<u8>, ContainerError> {
        let mut bytes = Vec::new();
        self.read(self.index.host, &mut bytes)?;
        Ok(bytes)
    }

    /// Every chunk of the file, in the order they are restored.
    pub fn chunks(&self) -> impl Iterator<Item = ChunkInfo<'_>> {
        self.index.segments.iter().flat_map(|segment| {
            segment
                .chunks
                .iter()
                .enumerate()
                .map(|(number, chunk)| ChunkInfo {
                    ingredient: &segment.name,
                    number,
                    first_key: &chunk.first_key,
                    entries: chunk.entries,
                    bytes: chunk.span.len,
                    skippable: chunk.skippable,
                })
        })
    }

    fn segment(&self, index: u32, name: &str) -> Option<&SegmentIndex> {
        self.index
            .segments
            .iter()
            .find(|segment| segment.index == index && segment.name == name)
    }

    /// How this file cut each ingredient, for the save that follows a restore from it.
    fn plan(&self) -> Vec<(u32, Vec<PlannedChunk>)> {
        self.index
            .segments
            .iter()
            .filter(|segment| segment.shape == Shape::Map)
            .map(|segment| {
                let chunks = segment
                    .chunks
                    .iter()
                    .map(|chunk| PlannedChunk {
                        first_key: chunk.first_key.clone(),
                        entries: chunk.entries,
                        keys: chunk.keys,
                    })
                    .collect();
                (segment.index, chunks)
            })
            .collect()
    }

    /// Restores the database from the file, replacing what it holds. Of the chunks that a restore
    /// may leave out (those of memos, which are run again when something reads them) `wanted` says
    /// which are restored; every other chunk is.
    ///
    /// Nothing is changed unless all of it restores. What the restore found out is given with what it cost.
    pub fn restore<Db: Database>(
        &self,
        outside: &mut crate::Outside<Db>,
        db: &mut Db,
        wanted: &dyn Fn(&ChunkInfo<'_>) -> bool,
    ) -> Result<(RestoreStats, crate::Restoration), ContainerError> {
        let started = std::time::Instant::now();
        let micros = |since: std::time::Instant| {
            u64::try_from(since.elapsed().as_micros()).unwrap_or(u64::MAX)
        };
        let mut header_bytes = Vec::new();
        self.read(self.index.header, &mut header_bytes)?;
        let header: SegmentHeader = rmp_serde::from_slice(&header_bytes)
            .map_err(|error| format_error(format!("the header is damaged: {error}")))?;
        let transaction = db.begin_restore(outside, header)?;
        let mut stats = RestoreStats {
            start_micros: micros(started),
            ..RestoreStats::default()
        };
        let mut bytes = Vec::new();
        let mut step = transaction.step();
        let mut restored_segments = 0;
        let complete = loop {
            let expected = match step {
                crate::RestoreStep::Segment(expected) => expected,
                crate::RestoreStep::Complete(complete) => break complete,
            };
            // The manifest says which segment is next, and the file has it or is not a file of this state.
            let segment = self
                .index
                .segments
                .iter()
                .find(|segment| segment.index == expected.index())
                .ok_or_else(|| {
                    format_error(format!(
                        "the file has no segment for ingredient {}, which the state says it has",
                        expected.index()
                    ))
                })?;
            restored_segments += 1;
            let reading = std::time::Instant::now();
            let restored: Vec<bool> = segment
                .chunks
                .iter()
                .enumerate()
                .map(|(number, chunk)| {
                    !chunk.skippable
                        || wanted(&ChunkInfo {
                            ingredient: &segment.name,
                            number,
                            first_key: &chunk.first_key,
                            entries: chunk.entries,
                            bytes: chunk.span.len,
                            skippable: true,
                        })
                })
                .collect();
            bytes.clear();
            if segment.shape == Shape::Map {
                let entries: u64 = segment
                    .chunks
                    .iter()
                    .zip(&restored)
                    .filter(|(_, restored)| **restored)
                    .map(|(chunk, _)| chunk.entries)
                    .sum();
                write_map_header(&mut bytes, entries);
            }
            for (chunk, restored) in segment.chunks.iter().zip(restored) {
                if restored {
                    self.read(chunk.span, &mut bytes)?;
                    stats.chunks_restored += 1;
                    stats.bytes_read += chunk.span.len;
                } else {
                    stats.chunks_skipped += 1;
                    stats.bytes_skipped += chunk.span.len;
                }
            }
            let read_micros = micros(reading);
            let decoding = std::time::Instant::now();
            let transaction = expected.restore(&mut rmp_serde::Deserializer::from_read_ref(
                bytes.as_slice(),
            ))?;
            stats.ingredients.push(IngredientRestore {
                name: segment.name.clone(),
                bytes: bytes.len() as u64,
                read_micros,
                decode_micros: micros(decoding),
            });
            step = transaction.step();
        };
        // A segment that the state does not say it has is not of this state: the restore is abandoned, as it is when one fails.
        if restored_segments != self.index.segments.len() {
            return Err(format_error(
                "the file has a segment that the state does not say it has",
            ));
        }
        let committing = std::time::Instant::now();
        let restoration = complete.commit();
        stats.commit_micros = micros(committing);
        Ok((stats, restoration))
    }
}

/// The index of the save whose trailer ends at `end`, if there is one that is whole there: where it starts, how long it is, and where
/// the trailer ends.
fn index_ending_at(file: &mut File, end: u64) -> Option<(Index, u64, u64, u64)> {
    if end < MAGIC.len() as u64 + TRAILER {
        return None;
    }
    file.seek(SeekFrom::Start(end - TRAILER)).ok()?;
    let mut trailer = [0; TRAILER as usize];
    file.read_exact(&mut trailer).ok()?;
    // The trailer is a length, a hash and the magic: taken apart by what each is, so none is looked for by position.
    let (length, rest) = trailer.split_first_chunk::<8>()?;
    let (hash, magic) = rest.split_first_chunk::<8>()?;
    if *magic != MAGIC {
        return None;
    }
    let length = u64::from_le_bytes(*length);
    let hash = u64::from_le_bytes(*hash);
    let body = end - MAGIC.len() as u64 - TRAILER;
    if length > body {
        return None;
    }
    let start = end - TRAILER - length;
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = vec![0; usize::try_from(length).ok()?];
    file.read_exact(&mut bytes).ok()?;
    if hash_of(&bytes) != hash {
        return None;
    }
    let index: Index = rmp_serde::from_slice(&bytes).ok()?;
    let saved_spans = [index.host, index.header].into_iter().chain(
        index
            .segments
            .iter()
            .flat_map(|segment| segment.chunks.iter().map(|chunk| chunk.span)),
    );
    for span in saved_spans {
        let span_end = span.offset.checked_add(span.len)?;
        if span.offset < MAGIC.len() as u64 || span_end > start {
            return None;
        }
    }
    Some((index, start, length, end))
}

/// The last index that is whole, looking from the end of a file whose end is not one: where a save that was writing onto it stopped.
fn find_last_index(file: &mut File, length: u64) -> Result<(Index, u64, u64, u64), ContainerError> {
    const BLOCK: u64 = 4 * 1024 * 1024;
    let mut block_end = length;
    loop {
        let start = block_end.saturating_sub(BLOCK);
        file.seek(SeekFrom::Start(start))?;
        let wanted = block_end - start;
        let mut block = Vec::new();
        io::Read::by_ref(file)
            .take(wanted)
            .read_to_end(&mut block)?;
        if block.len() as u64 != wanted {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
        }
        // From the last place in the block that could be the end of a trailer to the first.
        for at in (0..block.len().saturating_sub(MAGIC.len() - 1)).rev() {
            if block[at..at + MAGIC.len()] == MAGIC {
                let end = start + at as u64 + MAGIC.len() as u64;
                if end < length
                    && let Some(found) = index_ending_at(file, end)
                {
                    return Ok(found);
                }
            }
        }
        if start == 0 {
            return Err(format_error("the file has no index that is whole"));
        }
        // The next block ends where a magic that begins in this one could end.
        block_end = start + MAGIC.len() as u64 - 1;
    }
}

/// The file being written.
struct Writer {
    out: BufWriter<File>,
    position: u64,
    /// Whether what a save has of the last file is in the file being written (it is written onto the end of it), so that it is
    /// referred to where it is and not copied.
    onto_last: bool,
    /// Where the writing began.
    began: u64,
}

impl Writer {
    fn create(path: &Path) -> io::Result<Self> {
        let mut out = BufWriter::with_capacity(1 << 20, File::create(path)?);
        out.write_all(&MAGIC)?;
        Ok(Self {
            out,
            position: MAGIC.len() as u64,
            onto_last: false,
            began: 0,
        })
    }

    /// Writes onto the end of a file that is whole to `valid_end`, which is where what is written begins: what is after it is a save that
    /// did not finish, and is cut off.
    fn onto_end(path: &Path, valid_end: u64) -> io::Result<Self> {
        let file = std::fs::OpenOptions::new().write(true).open(path)?;
        file.set_len(valid_end)?;
        let mut out = BufWriter::with_capacity(1 << 20, file);
        out.seek(SeekFrom::Start(valid_end))?;
        Ok(Self {
            out,
            position: valid_end,
            onto_last: true,
            began: valid_end,
        })
    }

    fn write(&mut self, bytes: &[u8]) -> io::Result<Span> {
        let span = Span {
            offset: self.position,
            len: bytes.len() as u64,
        };
        self.out.write_all(bytes)?;
        self.position += span.len;
        Ok(span)
    }

    /// A chunk of the last file: where it is, if this is written onto the end of that file, and copied if not.
    fn copy(&mut self, from: &SavedFile, chunk: &Chunk) -> io::Result<Chunk> {
        if self.onto_last {
            return Ok(chunk.clone());
        }
        let mut bytes = Vec::new();
        from.read(chunk.span, &mut bytes)?;
        Ok(Chunk {
            span: self.write(&bytes)?,
            ..chunk.clone()
        })
    }
}

/// Where the last state had an ingredient: the file, and how it cut it.
type Last<'a> = Option<(&'a SavedFile, &'a SegmentIndex)>;

/// The entries of a map that are not yet a chunk.
struct Pending<'a> {
    start: usize,
    keys: Vec<std::borrow::Cow<'a, str>>,
}

impl Writer {
    fn flush<'a>(
        &mut self,
        kind: SegmentKind,
        bytes: &[u8],
        pending: &mut Pending<'a>,
        end: usize,
        chunks: &mut Vec<Chunk>,
    ) -> io::Result<()> {
        if !pending.keys.is_empty() {
            let first: &str = &pending.keys[0];
            chunks.push(Chunk {
                span: self.write(&bytes[pending.start..end])?,
                first_key: first.to_owned(),
                entries: pending.keys.len() as u64,
                keys: key_digest(pending.keys.iter().map(|key| &**key)),
                // What a memo reads through is in the chunk with the sets: that one is restored.
                skippable: kind == SegmentKind::Memos && !crate::chunks::is_table_key(first),
            });
        }
        *pending = Pending {
            start: end,
            keys: Vec::new(),
        };
        Ok(())
    }

    fn write_segment(
        &mut self,
        segment: Segment,
        bytes: &[u8],
        last: Last<'_>,
        stats: &mut SaveStats,
    ) -> Result<SegmentIndex, ContainerError> {
        let name = segment.name.to_owned();
        // The header says how many entries a map has, and a run of them that is a chunk of the last state is one entry (a
        // marker), so there are fewer: the entries are what there are till the end.
        let Some((_, mut at)) = map_header(bytes) else {
            let span = self.write(bytes)?;
            let chunk = Chunk {
                span,
                first_key: String::new(),
                entries: 0,
                keys: 0,
                skippable: false,
            };
            stats.chunks += 1;
            return Ok(SegmentIndex {
                index: segment.index,
                name,
                shape: Shape::Raw,
                chunks: vec![chunk],
            });
        };
        let mut chunks = Vec::new();
        let mut pending = Pending {
            start: at,
            keys: Vec::new(),
        };
        while at < bytes.len() {
            let (key, key_end) = read_key(bytes, at).ok_or_else(|| {
                format_error(format!(
                    "a key of `{name}` is cut short at byte {at} of {} (byte {:#04x})",
                    bytes.len(),
                    bytes.get(at).copied().unwrap_or(0)
                ))
            })?;
            let end = skip(bytes, key_end).ok_or_else(|| format_error("an entry is cut short"))?;
            if let Some(number) = key.strip_prefix(REUSED_PREFIX) {
                self.flush(segment.kind, bytes, &mut pending, at, &mut chunks)?;
                let (file, old) = last
                    .ok_or_else(|| format_error("a chunk is reused, and there is no last state"))?;
                let chunk = number
                    .parse::<usize>()
                    .ok()
                    .and_then(|number| old.chunks.get(number))
                    .ok_or_else(|| {
                        format_error("a chunk is reused that the last state did not have")
                    })?;
                chunks.push(self.copy(file, chunk)?);
                stats.chunks_reused += 1;
                stats.bytes_reused += chunk.span.len;
                pending = Pending {
                    start: end,
                    keys: Vec::new(),
                };
            } else {
                let cut_here = key_digest([&*key]) % CUT_EVERY == 0;
                // The table of sets is a chunk of its own (it is cut after the sets, and not in the middle of it), so that what is
                // taken from the last state is the table and not also the memos that happened to be cut with it.
                let ends_table = key == "sets" || key.starts_with("sets+");
                let is_table = crate::chunks::is_table_key(&key);
                pending.keys.push(key);
                let size = end - pending.start;
                let cut = ends_table
                    || (!is_table && (size >= MAX_CHUNK || (size >= MIN_CHUNK && cut_here)));
                if cut {
                    self.flush(segment.kind, bytes, &mut pending, end, &mut chunks)?;
                }
            }
            at = end;
        }
        self.flush(segment.kind, bytes, &mut pending, at, &mut chunks)?;
        stats.chunks += chunks.len() as u64;
        Ok(SegmentIndex {
            index: segment.index,
            name,
            shape: Shape::Map,
            chunks,
        })
    }
}

/// Saves the database to `path`, with `host` (what the host keeps outside the database, which
/// [`SavedFile::host`] gives back).
///
/// `last` is the file the database was restored from, if it was: what nothing has changed since is
/// copied from it and not encoded again. It must be that file, as the database restored it.
///
/// The file is written beside `path` and moved to it when it is whole, so `path` may be `last`.
pub fn save<Db: Database>(
    outside: &mut crate::Outside<Db>,
    db: &mut Db,
    host: &[u8],
    last: Option<&SavedFile>,
    path: &Path,
) -> Result<SaveStats, ContainerError> {
    let mut temporary: PathBuf = path.to_owned();
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(".saving");
    temporary.set_file_name(name);

    // What is already in the last file stays where it is and is written onto, unless so much of it is dead that it is better written
    // again: onto the file itself if it is the one at `path`, and onto a clone of it if not.
    let mode = match last {
        Some(last) if !last.wants_rewriting() && last.is_at(path) => SaveMode::Appended,
        Some(last) if !last.wants_rewriting() && last.path.exists() => SaveMode::Cloned,
        _ => SaveMode::Whole,
    };
    let save_started = std::time::Instant::now();
    let mut phases = SavePhases::default();
    let micros =
        |since: std::time::Instant| u64::try_from(since.elapsed().as_micros()).unwrap_or(u64::MAX);
    let mut writer = match (mode, last) {
        (SaveMode::Appended, Some(last)) => Writer::onto_end(path, last.valid_end)?,
        (SaveMode::Cloned, Some(last)) => {
            // Cloned from the file as it is now: the last file's bytes up to where it is whole are what its index refers to.
            std::fs::copy(&last.path, &temporary)?;
            Writer::onto_end(&temporary, last.valid_end)?
        }
        _ => Writer::create(&temporary)?,
    };
    let host = writer.write(host)?;
    if let Some(last) = last {
        // A memo that was restored and has not been read since a revision began says, in what is saved of it, that it was verified
        // in an earlier one, and is not the bytes the last file had, though nothing it reads has changed: the ones that can be
        // shown unchanged are marked so, as a verification would have, and are what they were.
        let certifying = std::time::Instant::now();
        db.certify_unchanged_memos(outside);
        phases.certify = micros(certifying);
        db.set_chunk_plan(outside, last.plan());
    }
    let mut stats = SaveStats::default();
    let saving = std::time::Instant::now();
    // When the last ingredient was done, to say what the database does after it and between each.
    let mut last_done: Option<std::time::Instant> = None;
    let mut header = Vec::new();
    let mut segments: Vec<SegmentIndex> = Vec::new();
    let mut sink = ContainerSink {
        header: &mut header,
        segments: &mut segments,
        stats: &mut stats,
        phases: &mut phases,
        last_done: &mut last_done,
        writer: &mut writer,
        last,
        saving,
    };
    db.save_segments(outside, &mut sink)?;
    phases.after_last = micros(last_done.unwrap_or(saving));
    let finishing = std::time::Instant::now();
    let header = writer.write(&header)?;
    let index = rmp_serde::to_vec(&Index {
        host,
        header,
        segments,
    })?;
    writer.write(&index)?;
    writer.out.write_all(&(index.len() as u64).to_le_bytes())?;
    writer.out.write_all(&hash_of(&index).to_le_bytes())?;
    writer.out.write_all(&MAGIC)?;
    writer.out.flush()?;
    stats.bytes = writer.position + TRAILER;
    stats.bytes_written = stats.bytes - writer.began;
    stats.mode = mode;
    drop(writer);
    if mode != SaveMode::Appended {
        put_in_place(&temporary, path)?;
    }
    phases.finish = micros(finishing);
    phases.total = micros(save_started);
    stats.phases = phases;
    Ok(stats)
}

fn micros_since(since: std::time::Instant) -> u64 {
    u64::try_from(since.elapsed().as_micros()).unwrap_or(u64::MAX)
}

/// What [`save`] collects the saved database into: the header in memory, and each ingredient in the file.
struct ContainerSink<'a> {
    header: &'a mut Vec<u8>,
    segments: &'a mut Vec<SegmentIndex>,
    stats: &'a mut SaveStats,
    phases: &'a mut SavePhases,
    /// When the last ingredient was done, to say what the database does after it and between each.
    last_done: &'a mut Option<std::time::Instant>,
    writer: &'a mut Writer,
    last: Option<&'a SavedFile>,
    saving: std::time::Instant,
}

impl crate::SegmentSink for ContainerSink<'_> {
    type Error = ContainerError;

    fn header<T: serde::Serialize>(&mut self, part: &T) -> Result<(), ContainerError> {
        Ok(rmp_serde::encode::write(self.header, part)?)
    }

    fn segment<T: serde::Serialize>(
        &mut self,
        segment: crate::Segment,
        part: &T,
    ) -> Result<(), ContainerError> {
        let Self {
            segments,
            stats,
            phases,
            last_done,
            writer,
            last,
            saving,
            ..
        } = self;
        let (last, saving) = (*last, *saving);
        stats.segments += 1;
        let started = std::time::Instant::now();
        match last_done {
            None => phases.before_first = micros_since(saving),
            Some(done) => {
                phases.between += u64::try_from((started - *done).as_micros()).unwrap_or(u64::MAX)
            }
        }
        let (reused_before, chunks_before, chunks_reused_before) =
            (stats.bytes_reused, stats.chunks, stats.chunks_reused);
        let old = last.and_then(|file| Some((file, file.segment(segment.index, segment.name)?)));
        if segment.unchanged
            && let Some((file, old)) = old
        {
            let chunks = old
                .chunks
                .iter()
                .map(|chunk| writer.copy(file, chunk))
                .collect::<io::Result<Vec<_>>>()?;
            stats.segments_copied += 1;
            stats.chunks += chunks.len() as u64;
            stats.chunks_reused += chunks.len() as u64;
            stats.bytes_reused += chunks.iter().map(|chunk| chunk.span.len).sum::<u64>();
            let made = SegmentIndex {
                chunks,
                ..old.clone()
            };
            stats.ingredients.push(IngredientSave {
                copied: true,
                ..made.summary(
                    stats.bytes_reused - reused_before,
                    stats.chunks - chunks_before,
                    stats.chunks_reused - chunks_reused_before,
                    u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
                )
            });
            segments.push(made);
            phases.ingredients += micros_since(started);
            **last_done = Some(std::time::Instant::now());
            return Ok(());
        }
        let mut bytes = Vec::new();
        rmp_serde::encode::write(&mut bytes, part)?;
        let made = writer.write_segment(segment, &bytes, old, stats)?;
        stats.ingredients.push(made.summary(
            stats.bytes_reused - reused_before,
            stats.chunks - chunks_before,
            stats.chunks_reused - chunks_reused_before,
            u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
        ));
        segments.push(made);
        phases.ingredients += micros_since(started);
        **last_done = Some(std::time::Instant::now());
        Ok(())
    }
}

/// Moves the file that is whole to `path`, which is replaced if it is there.
///
/// A rename onto a file that is there makes some filesystems (btrfs) write out the data of the new file before it returns, as a
/// guard against a crash that leaves the name with nothing in it: for a saved database that is seconds (8.7 s of an 884 MB file's
/// save), though nothing needs it. The file that is there is moved aside first, so the name is free when the new one is put on it
/// (the old file is whole at every moment, under one name or the other, and is put back if the new one cannot be moved), and it is
/// removed after.
fn put_in_place(whole: &Path, path: &Path) -> io::Result<()> {
    if !path.exists() {
        return std::fs::rename(whole, path);
    }
    let mut aside_name = path.file_name().unwrap_or_default().to_owned();
    aside_name.push(".replaced");
    let aside = path.with_file_name(aside_name);
    std::fs::rename(path, &aside)?;
    if let Err(error) = std::fs::rename(whole, path) {
        std::fs::rename(&aside, path).ok();
        return Err(error);
    }
    std::fs::remove_file(&aside).ok();
    Ok(())
}

/// The number of entries of the MessagePack map that `bytes` begins with, and where the first entry is.
fn map_header(bytes: &[u8]) -> Option<(usize, usize)> {
    match *bytes.first()? {
        byte @ 0x80..=0x8f => Some(((byte & 0x0f) as usize, 1)),
        0xde => Some((
            usize::from(u16::from_be_bytes(bytes.get(1..3)?.try_into().ok()?)),
            3,
        )),
        0xdf => Some((
            u32::from_be_bytes(bytes.get(1..5)?.try_into().ok()?) as usize,
            5,
        )),
        _ => None,
    }
}

fn write_map_header(bytes: &mut Vec<u8>, count: u64) {
    if count < 16 {
        bytes.push(0x80 | count as u8);
    } else if count < 1 << 16 {
        bytes.push(0xde);
        bytes.extend_from_slice(&(count as u16).to_be_bytes());
    } else {
        bytes.push(0xdf);
        bytes.extend_from_slice(&(count as u32).to_be_bytes());
    }
}

/// What a key says of the entry, and where it ends: its text if it is text, which is what a memo ingredient has, and what it is
/// written as in hexadecimal if it is not (the key of an input is a number), so that every key has a name to be told by.
fn read_key(bytes: &[u8], at: usize) -> Option<(std::borrow::Cow<'_, str>, usize)> {
    if let Some((text, end)) = read_str(bytes, at) {
        return Some((text.into(), end));
    }
    let end = skip(bytes, at)?;
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut hex = String::with_capacity(2 * (end - at));
    for &byte in &bytes[at..end] {
        hex.push(HEX[usize::from(byte >> 4)] as char);
        hex.push(HEX[usize::from(byte & 0xf)] as char);
    }
    Some((hex.into(), end))
}

/// The text at `at`, and where it ends.
fn read_str(bytes: &[u8], at: usize) -> Option<(&str, usize)> {
    let (length, start) = match *bytes.get(at)? {
        byte @ 0xa0..=0xbf => ((byte & 0x1f) as usize, at + 1),
        0xd9 => (usize::from(*bytes.get(at + 1)?), at + 2),
        0xda => (
            usize::from(u16::from_be_bytes(
                bytes.get(at + 1..at + 3)?.try_into().ok()?,
            )),
            at + 3,
        ),
        0xdb => (
            u32::from_be_bytes(bytes.get(at + 1..at + 5)?.try_into().ok()?) as usize,
            at + 5,
        ),
        _ => return None,
    };
    let end = start.checked_add(length)?;
    Some((std::str::from_utf8(bytes.get(start..end)?).ok()?, end))
}

/// Where the MessagePack value at `at` ends.
fn skip(bytes: &[u8], at: usize) -> Option<usize> {
    let number = |from: usize, length: usize| -> Option<usize> {
        Some(
            bytes
                .get(from..from.checked_add(length)?)?
                .iter()
                .fold(0usize, |n, &b| n << 8 | usize::from(b)),
        )
    };
    let many = |mut at: usize, count: usize| -> Option<usize> {
        for _ in 0..count {
            at = skip(bytes, at)?;
        }
        Some(at)
    };
    let end = |at: usize| (at <= bytes.len()).then_some(at);
    match *bytes.get(at)? {
        0x00..=0x7f | 0xe0..=0xff | 0xc0 | 0xc2 | 0xc3 => end(at + 1),
        byte @ 0x80..=0x8f => many(at + 1, 2 * (byte & 0x0f) as usize),
        byte @ 0x90..=0x9f => many(at + 1, (byte & 0x0f) as usize),
        byte @ 0xa0..=0xbf => end(at + 1 + (byte & 0x1f) as usize),
        0xc4 | 0xd9 => end(at + 2 + number(at + 1, 1)?),
        0xc5 | 0xda => end(at + 3 + number(at + 1, 2)?),
        0xc6 | 0xdb => end(at + 5 + number(at + 1, 4)?),
        0xc7 => end(at + 3 + number(at + 1, 1)?),
        0xc8 => end(at + 4 + number(at + 1, 2)?),
        0xc9 => end(at + 6 + number(at + 1, 4)?),
        0xca | 0xce | 0xd2 => end(at + 5),
        0xcb | 0xcf | 0xd3 => end(at + 9),
        0xcc | 0xd0 => end(at + 2),
        0xcd | 0xd1 => end(at + 3),
        0xd4 => end(at + 3),
        0xd5 => end(at + 4),
        0xd6 => end(at + 6),
        0xd7 => end(at + 10),
        0xd8 => end(at + 18),
        0xdc => many(at + 3, number(at + 1, 2)?),
        0xdd => many(at + 5, number(at + 1, 4)?),
        0xde => many(at + 3, 2 * number(at + 1, 2)?),
        0xdf => many(at + 5, 2 * number(at + 1, 4)?),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{map_header, read_str, skip, write_map_header};

    fn encoded<T: serde::Serialize>(value: &T) -> Vec<u8> {
        rmp_serde::to_vec(value).unwrap()
    }

    #[test]
    fn a_value_ends_where_its_encoding_does() {
        let long = "x".repeat(300);
        let many: Vec<u32> = (0..70_000).collect();
        for bytes in [
            encoded(&1u8),
            encoded(&-5i64),
            encoded(&u64::MAX),
            encoded(&1.5f32),
            encoded(&2.5f64),
            encoded(&"short"),
            encoded(&long),
            encoded(&(1, "two", [3u8, 4])),
            encoded(&many),
            encoded(&Option::<u8>::None),
            encoded(&std::collections::BTreeMap::from([
                ("a", vec![1, 2]),
                ("b", vec![]),
            ])),
            encoded(&serde_bytes_like(&[1, 2, 3])),
        ] {
            let mut doubled = bytes.clone();
            doubled.extend_from_slice(&bytes);
            assert_eq!(skip(&doubled, 0), Some(bytes.len()));
            assert_eq!(skip(&doubled, bytes.len()), Some(doubled.len()));
        }
    }

    /// A byte string (`bin 8`), which is how a blob is written.
    fn serde_bytes_like(bytes: &[u8]) -> Vec<u8> {
        let mut out = vec![0xc4, bytes.len() as u8];
        out.extend_from_slice(bytes);
        out
    }

    #[test]
    fn a_value_that_is_cut_short_is_not_a_value() {
        let bytes = encoded(&(1, "two", [3u8, 4]));
        for length in 0..bytes.len() {
            assert_eq!(skip(&bytes[..length], 0), None, "{length}");
        }
        assert_eq!(skip(&[0xc1], 0), None);
    }

    #[test]
    fn a_map_header_is_written_as_it_is_read() {
        for count in [0u64, 1, 15, 16, 65_535, 65_536, 1 << 20] {
            let mut bytes = Vec::new();
            write_map_header(&mut bytes, count);
            assert_eq!(
                map_header(&bytes),
                Some((count as usize, bytes.len())),
                "{count}"
            );
        }
        assert_eq!(map_header(&encoded(&[1, 2])), None);
    }

    #[test]
    fn a_key_is_read_as_text() {
        let long = "k".repeat(70_000);
        for key in ["a", "universe", &"b".repeat(40), &"c".repeat(300), &long] {
            let bytes = encoded(&key);
            assert_eq!(read_str(&bytes, 0), Some((key, bytes.len())));
        }
        assert_eq!(read_str(&encoded(&7), 0), None);
    }
}
