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

const MAGIC: [u8; 8] = *b"SALSACK1";
/// The length of the index, and the magic again.
const TRAILER: u64 = 16;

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
}

/// What a restore did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RestoreStats {
    pub chunks_restored: u64,
    pub chunks_skipped: u64,
    pub bytes_read: u64,
    pub bytes_skipped: u64,
}

/// A file that a database was saved to.
pub struct SavedFile {
    file: Mutex<File>,
    index: Index,
}

impl std::fmt::Debug for SavedFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SavedFile")
            .field("segments", &self.index.segments.len())
            .finish()
    }
}

impl SavedFile {
    /// Opens the file, and reads the index of it.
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
        file.seek(SeekFrom::End(-(TRAILER as i64)))?;
        let mut trailer = [0; TRAILER as usize];
        file.read_exact(&mut trailer)?;
        if trailer[8..] != MAGIC {
            return Err(format_error("the file does not end as one that is saved"));
        }
        let index_length = u64::from_le_bytes(trailer[..8].try_into().expect("eight bytes"));
        let body = length - MAGIC.len() as u64 - TRAILER;
        if index_length > body {
            return Err(format_error("the index is longer than the file"));
        }
        let index_start = length - TRAILER - index_length;
        file.seek(SeekFrom::Start(index_start))?;
        let mut bytes = vec![0; index_length as usize];
        file.read_exact(&mut bytes)?;
        let index: Index = rmp_serde::from_slice(&bytes)
            .map_err(|error| format_error(format!("the index is damaged: {error}")))?;
        let saved = Self {
            file: Mutex::new(file),
            index,
        };
        saved.check_spans(index_start)?;
        Ok(saved)
    }

    /// Every span is in the body of the file, and an entry of a map has a map to be in.
    fn check_spans(&self, body_end: u64) -> Result<(), ContainerError> {
        let spans = [self.index.host, self.index.header].into_iter().chain(
            self.index
                .segments
                .iter()
                .flat_map(|segment| segment.chunks.iter().map(|chunk| chunk.span)),
        );
        for span in spans {
            let end = span.offset.checked_add(span.len);
            if span.offset < MAGIC.len() as u64 || end.is_none_or(|end| end > body_end) {
                return Err(format_error("a chunk is not in the file"));
            }
        }
        Ok(())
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
    /// Nothing is changed unless all of it restores.
    pub fn restore(
        &self,
        db: &mut dyn Database,
        wanted: &dyn Fn(&ChunkInfo<'_>) -> bool,
    ) -> Result<RestoreStats, ContainerError> {
        let mut header_bytes = Vec::new();
        self.read(self.index.header, &mut header_bytes)?;
        let header: SegmentHeader = rmp_serde::from_slice(&header_bytes)
            .map_err(|error| format_error(format!("the header is damaged: {error}")))?;
        let mut transaction = <dyn Database>::begin_restore(db, header)?;
        let mut stats = RestoreStats::default();
        let mut bytes = Vec::new();
        for segment in &self.index.segments {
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
            transaction.restore_segment(
                segment.index,
                &mut rmp_serde::Deserializer::new(bytes.as_slice()),
            )?;
        }
        transaction.commit()?;
        Ok(stats)
    }
}

/// The file being written.
struct Writer {
    out: BufWriter<File>,
    position: u64,
}

impl Writer {
    fn create(path: &Path) -> io::Result<Self> {
        let mut out = BufWriter::with_capacity(1 << 20, File::create(path)?);
        out.write_all(&MAGIC)?;
        Ok(Self {
            out,
            position: MAGIC.len() as u64,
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

    /// A chunk of the last file, copied.
    fn copy(&mut self, from: &SavedFile, chunk: &Chunk) -> io::Result<Chunk> {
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
pub fn save(
    db: &mut dyn Database,
    host: &[u8],
    last: Option<&SavedFile>,
    path: &Path,
) -> Result<SaveStats, ContainerError> {
    let mut temporary: PathBuf = path.to_owned();
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(".saving");
    temporary.set_file_name(name);

    let save_started = std::time::Instant::now();
    let mut phases = SavePhases::default();
    let micros =
        |since: std::time::Instant| u64::try_from(since.elapsed().as_micros()).unwrap_or(u64::MAX);
    let mut writer = Writer::create(&temporary)?;
    let host = writer.write(host)?;
    if let Some(last) = last {
        // A memo that was restored and has not been read since a revision began says, in what is saved of it, that it was verified
        // in an earlier one, and is not the bytes the last file had, though nothing it reads has changed: the ones that can be
        // shown unchanged are marked so, as a verification would have, and are what they were.
        let certifying = std::time::Instant::now();
        db.certify_unchanged_memos();
        phases.certify = micros(certifying);
        db.set_chunk_plan(last.plan());
    }
    let mut stats = SaveStats::default();
    let saving = std::time::Instant::now();
    // When the last ingredient was done, to say what the database does after it and between each.
    let mut last_done: Option<std::time::Instant> = None;
    let mut header = Vec::new();
    let mut segments: Vec<SegmentIndex> = Vec::new();
    db.save_segments::<ContainerError>(
        |part| Ok(rmp_serde::encode::write(&mut header, part)?),
        |segment, part| {
            stats.segments += 1;
            let started = std::time::Instant::now();
            match last_done {
                None => phases.before_first = micros(saving),
                Some(done) => {
                    phases.between +=
                        u64::try_from((started - done).as_micros()).unwrap_or(u64::MAX)
                }
            }
            let (reused_before, chunks_before, chunks_reused_before) =
                (stats.bytes_reused, stats.chunks, stats.chunks_reused);
            let old =
                last.and_then(|file| Some((file, file.segment(segment.index, segment.name)?)));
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
                stats.ingredients.push(made.summary(
                    stats.bytes_reused - reused_before,
                    stats.chunks - chunks_before,
                    stats.chunks_reused - chunks_reused_before,
                    u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
                ));
                segments.push(made);
                phases.ingredients += micros(started);
                last_done = Some(std::time::Instant::now());
                return Ok(());
            }
            let mut bytes = Vec::new();
            rmp_serde::encode::write(&mut bytes, part)?;
            let made = writer.write_segment(segment, &bytes, old, &mut stats)?;
            stats.ingredients.push(made.summary(
                stats.bytes_reused - reused_before,
                stats.chunks - chunks_before,
                stats.chunks_reused - chunks_reused_before,
                u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
            ));
            segments.push(made);
            phases.ingredients += micros(started);
            last_done = Some(std::time::Instant::now());
            Ok(())
        },
    )?;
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
    writer.out.write_all(&MAGIC)?;
    writer.out.flush()?;
    stats.bytes = writer.position + TRAILER;
    drop(writer);
    put_in_place(&temporary, path)?;
    phases.finish = micros(finishing);
    phases.total = micros(save_started);
    stats.phases = phases;
    Ok(stats)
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
    let hex = bytes[at..end]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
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
