//! RR v4 through v8: the graph's tables as they are in memory, each in its own section of the file, so
//! that opening a graph maps the file instead of reading it. Little endian.
//!
//! The file starts with one page: the magic, the version, the file's length, the list of
//! sections and a CRC of the page. Every section has a CRC as well. [`Graph::open`] checks the
//! page and the small sections it decodes; [`Graph::verify`] checks every byte.
mod delta;
mod old;
pub(super) use delta::Base;

use crate::table::Mapping;
use crate::{
    ArcId, BarrierUse, Coord, Diagnostics, Graph, GraphBuilder, Mode, Segment, Vertex,
    cells::{Cells, Level, Overlay},
    policy_groups::Group,
    search,
    spatial_index::Index,
    table::{Table, map_file},
    tags::TagStore,
};
use anyhow::{Context, Result, ensure};
use bytemuck::Pod;
use rayon::prelude::*;
use std::{
    fs::File,
    io::{BufWriter, Read, Seek, SeekFrom, Write},
    path::Path,
    sync::Arc,
};

const MAGIC: &[u8; 8] = b"RUSTROUT";
pub(super) const VERSION: u32 = 4;
/// Patched tables can keep old row numbers and append a vertex to any cell. A v4
/// reader assumes the final vertex belongs to the last cell, so it must reject these.
pub(super) const PATCHED: u32 = 5;
/// Retired segment IDs are represented by all-zero slots and never reassigned.
pub(super) const STABLE: u32 = 6;
/// Retired vertex slots keep subsequent junction IDs stable.
pub(super) const STABLE_VERTICES: u32 = 7;
/// Retired slots retain OSM keys. Sparse rows override the base adjacency.
pub(super) const INCREMENTAL: u32 = 8;
/// Sections start on a page, so that reading one table does not touch another.
pub(super) const PAGE: usize = 4096;
const ENTRY: usize = 32;
/// Magic, version, number of sections and file length come before the list.
const LIST: usize = 24;

/// What a section holds. Numbers are part of the format: never reuse one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub(crate) enum Section {
    Meta = 1,
    Vertices = 2,
    Segments = 3,
    Points = 4,
    Offsets = 5,
    Arcs = 6,
    NodeOrder = 7,
    WayOrder = 8,
    Groups = 9,
    ClassEnds = 10,
    ClassTags = 11,
    ClassPairEnds = 12,
    ClassBytes = 13,
    BarrierEnds = 14,
    BarrierTags = 15,
    BarrierPairEnds = 16,
    BarrierBytes = 17,
    BarrierUse = 18,
    Restrictions = 19,
    RepeatedLights = 20,
    IndexIds = 21,
    IndexBoxes = 22,
    /// One per mode.
    Components = 23,
    /// The cells of each coarser level, one part per level.
    CellsUp = 24,
    /// The ways through cells, one part per mode and level.
    CellRows = 25,
    CellEntries = 26,
    CellExits = 27,
    CellPrices = 28,
    /// One part per mode.
    AreasByCell = 29,
    AreasByArea = 30,
    Connectivity = 31,
    AdjacencyEdits = 32,
}

/// The part of a table that exists per mode and level of cells.
fn part(mode: Mode, level: usize) -> u32 {
    mode as u32 * 16 + level as u32
}

/// The small values of a graph.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct Meta {
    source_sha256: [u8; 32],
    diagnostics: Diagnostics,
    restrictions: u32,
    by_place: bool,
    /// The rules that `bounds` and the components were worked out with.
    default_rules: [u8; 32],
    bounds: [search::Bounds; 3],
}

#[derive(Clone, Copy, Debug)]
struct Entry {
    kind: u32,
    /// Distinguishes sections of one kind, such as one table per mode.
    part: u32,
    start: u64,
    len: u64,
    crc: u32,
}

/// Writes sections one after the other, then the page that lists them.
pub(crate) struct Writer<'a> {
    out: BufWriter<&'a mut File>,
    at: u64,
    entries: Vec<Entry>,
    previous: Option<Previous>,
    verified: Option<&'a Base>,
    limit: u64,
    shared: u64,
    from_scratch: u64,
    checks: Vec<(u64, usize, u32)>,
    version: u32,
}

/// Equal-length replacements cancel the CRC's initial and final offsets.
/// Combining with an all-zero CRC shifts the difference past the untouched suffix.
fn shifted_difference(old: &[u8], new: &[u8], suffix: usize) -> u32 {
    debug_assert_eq!(old.len(), new.len());
    let mut delta = crc32fast::Hasher::new_with_initial_len(
        crc32fast::hash(old) ^ crc32fast::hash(new),
        new.len() as u64,
    );
    if suffix > 0 {
        delta.combine(&crc32fast::Hasher::new_with_initial_len(0, suffix as u64));
    }
    delta.finalize()
}

impl Writer<'_> {
    /// Reuse a verified section's checksum only when both the mapping and
    /// the cloned extent refer to exactly the same bytes of the same revision.
    fn table<T: Pod>(&mut self, kind: Section, part: u32, table: &Table<T>) -> Result<()> {
        let start = self.at.next_multiple_of(PAGE as u64);
        let bytes = bytemuck::cast_slice(table);
        let len = bytes.len() as u64;
        let Some((source, old)) = self
            .verified
            .and_then(|base| base.inherited(table))
            .and_then(|source| {
                let prev = &self.previous.as_ref()?.sections;
                let old = *prev.entry(kind, part)?;
                (source.map.same_revision(&prev.map)
                    && old.start == source.start as u64
                    && old.len == source.bytes as u64
                    && len >= old.len)
                    .then_some((source, old))
            })
        else {
            return self.section(kind, part, &table[..]);
        };
        ensure!(
            start.saturating_add(len) <= self.limit,
            "graph store size limit exceeded"
        );
        let prefix = if start == old.start {
            old.len
        } else {
            let (copied, reference) =
                self.previous
                    .as_ref()
                    .unwrap()
                    .align(self.out.get_ref(), kind, part, start, len);
            if reference != Some(old.start) {
                return self.section(kind, part, &table[..]);
            }
            copied
        };
        self.append(&[0; PAGE][..(start - self.at) as usize], Some(self.at))?;
        let original = &source.map[source.start..source.start + source.bytes];
        let mut crc = old.crc;
        let mut pages = source
            .pages(size_of::<T>())
            .filter(|&p| {
                let lo = p * PAGE;
                let hi = (lo + PAGE).min(original.len());
                original[lo..hi] != bytes[lo..hi]
            })
            .peekable();
        while let Some(page) = pages.next() {
            let lo = page * PAGE;
            let mut hi = lo + PAGE;
            // Group consecutive writes and checksum adjustments. Bound each
            // read-back job even when a sorted lookup table shifts by many rows.
            while hi - lo < 16 << 20 && pages.next_if_eq(&(hi / PAGE)).is_some() {
                hi += PAGE;
            }
            hi = hi.min(original.len());
            crc ^= shifted_difference(&original[lo..hi], &bytes[lo..hi], original.len() - hi);
            if (lo as u64) < prefix {
                self.skip_to(start + lo as u64)?;
                self.write_run(table, lo, &bytes[lo..hi.min(prefix as usize)])?;
            }
        }
        self.skip_to(start + prefix)?;
        // The last incomplete page cannot be relocated. It is included
        // in the inherited CRC but must be written at its new position.
        let mut hash = crc32fast::Hasher::new_with_initial_len(crc, old.len);
        hash.update(&bytes[original.len()..]);
        for chunk in bytes[prefix as usize..].chunks(1 << 20) {
            self.write_checked(chunk)?;
        }
        self.entries.push(Entry {
            kind: kind as u32,
            part,
            start,
            len,
            crc: hash.finalize(),
        });
        Ok(())
    }

    fn skip_to(&mut self, at: u64) -> Result<()> {
        if at != self.at {
            self.out.seek(SeekFrom::Start(at))?;
            self.shared += at - self.at;
            self.at = at;
        }
        Ok(())
    }

    /// Repacking a growing cell matrix or ID index already put the new
    /// suffix on disk. Share long runs with the scratch file until it closes.
    fn write_run<T: Pod>(&mut self, table: &Table<T>, offset: usize, bytes: &[u8]) -> Result<()> {
        #[cfg(target_os = "linux")]
        if bytes.len() >= 1 << 20
            && bytes.len().is_multiple_of(PAGE)
            && let Some(file) = table.scratch_file()
            && clone_range(
                file,
                offset as u64,
                self.out.get_ref(),
                self.at,
                bytes.len() as u64,
            )
        {
            self.checks
                .push((self.at, bytes.len(), crc32fast::hash(bytes)));
            self.at += bytes.len() as u64;
            self.from_scratch += bytes.len() as u64;
            self.out.seek(SeekFrom::Start(self.at))?;
            return Ok(());
        }
        #[cfg(not(target_os = "linux"))]
        let _ = (table, offset);
        self.write_checked(bytes)
    }

    fn write_checked(&mut self, bytes: &[u8]) -> Result<()> {
        self.checks
            .push((self.at, bytes.len(), crc32fast::hash(bytes)));
        self.append(bytes, None)
    }

    // When the temporary file is a private reflink, skip runs of identical pages.
    // Always write padding too, as the previous section may have been longer.
    fn append(&mut self, bytes: &[u8], reference: Option<u64>) -> Result<()> {
        self.at += bytes.len() as u64;
        ensure!(self.at <= self.limit, "graph store size limit exceeded");
        let (Some(old), Some(reference)) = (&self.previous, reference) else {
            self.out.write_all(bytes)?;
            return Ok(());
        };
        let mut skip = 0;
        for (i, page) in bytes.chunks(PAGE).enumerate() {
            let at = reference as usize + i * PAGE;
            if old.sections.map.get(at..at + page.len()) == Some(page) {
                skip += page.len() as i64;
            } else {
                if skip > 0 {
                    self.out.seek(SeekFrom::Current(skip))?;
                    self.shared += skip as u64;
                    skip = 0;
                }
                self.out.write_all(page)?;
            }
        }
        if skip > 0 {
            self.out.seek(SeekFrom::Current(skip))?;
            self.shared += skip as u64;
        }
        Ok(())
    }

    pub(crate) fn section<T: Pod>(&mut self, kind: Section, part: u32, rows: &[T]) -> Result<()> {
        self.chunks(kind, part, [rows])
    }

    /// One section from several slices.
    pub(crate) fn chunks<'r, T: Pod>(
        &mut self,
        kind: Section,
        part: u32,
        chunks: impl IntoIterator<Item = &'r [T]>,
    ) -> Result<()> {
        let start = self.at.next_multiple_of(PAGE as u64);
        self.append(&[0; PAGE][..(start - self.at) as usize], Some(self.at))?;
        let chunks: Vec<_> = chunks.into_iter().collect();
        let size = chunks
            .iter()
            .map(|rows| size_of_val(*rows) as u64)
            .sum::<u64>();
        ensure!(
            start.saturating_add(size) <= self.limit,
            "graph store size limit exceeded"
        );
        let (prefix, reference) = self.previous.as_ref().map_or((0, None), |old| {
            old.align(self.out.get_ref(), kind, part, start, size)
        });
        let mut hash = crc32fast::Hasher::new();
        let mut len = 0;
        for rows in chunks {
            // In pieces, so that a big table's pages can be dropped again behind the writer.
            for bytes in bytemuck::cast_slice::<T, u8>(rows).chunks(1 << 20) {
                hash.update(bytes);
                let shared = self.shared;
                let offset = self.at;
                // Only complete pages were relocated. The final partial page and
                // any new tail still belong to the initial whole-file clone.
                let split = prefix.saturating_sub(len).min(bytes.len() as u64) as usize;
                if split > 0 {
                    self.append(&bytes[..split], reference.map(|at| at + len))?;
                }
                if split < bytes.len() {
                    self.append(&bytes[split..], Some(self.at))?;
                }
                // Unwritten bytes matched the immutable source before the reflink
                // was published. Read back only chunks containing actual writes.
                if self.previous.is_some() && self.shared - shared != bytes.len() as u64 {
                    self.checks
                        .push((offset, bytes.len(), crc32fast::hash(bytes)));
                }
                len += bytes.len() as u64;
            }
        }
        debug_assert_eq!(self.at, start + len);
        self.entries.push(Entry {
            kind: kind as u32,
            part,
            start,
            len,
            crc: hash.finalize(),
        });
        Ok(())
    }

    fn finish(mut self) -> Result<Vec<(u64, usize, u32)>> {
        ensure!(
            LIST + self.entries.len() * ENTRY <= PAGE - 4,
            "too many graph sections"
        );
        let mut page = Vec::with_capacity(PAGE);
        page.extend(MAGIC);
        page.extend(self.version.to_le_bytes());
        page.extend((self.entries.len() as u32).to_le_bytes());
        page.extend(self.at.to_le_bytes());
        for e in &self.entries {
            page.extend(e.kind.to_le_bytes());
            page.extend(e.part.to_le_bytes());
            page.extend(e.start.to_le_bytes());
            page.extend(e.len.to_le_bytes());
            page.extend(e.crc.to_le_bytes());
            page.extend([0; 4]);
        }
        page.resize(PAGE - 4, 0);
        page.extend(crc32fast::hash(&page).to_le_bytes());
        self.out.seek(SeekFrom::Start(0))?;
        self.out.write_all(&page)?;
        self.out.flush()?;
        self.out.get_ref().set_len(self.at)?;
        if self.previous.is_some() {
            tracing::info!(
                skipped_bytes = self.shared,
                scratch_bytes = self.from_scratch,
                file_bytes = self.at,
                "saved graph using a private reflink"
            );
        }
        Ok(self.checks)
    }
}

/// The sections of a mapped file.
pub(crate) struct Sections {
    map: Arc<Mapping>,
    entries: Vec<Entry>,
}

impl Sections {
    fn read(file: &File) -> Result<Self> {
        let map = map_file(file)?;
        let page = map.get(..PAGE).context("truncated graph")?;
        let number = |at: usize| u32::from_le_bytes(page[at..at + 4].try_into().expect("4 bytes"));
        let long = |at: usize| u64::from_le_bytes(page[at..at + 8].try_into().expect("8 bytes"));
        ensure!(
            crc32fast::hash(&page[..PAGE - 4]) == number(PAGE - 4),
            "graph checksum mismatch"
        );
        ensure!(long(16) == map.len() as u64, "truncated graph");
        let count = number(12) as usize;
        ensure!(LIST + count * ENTRY <= PAGE - 4, "invalid graph sections");
        let entries: Vec<_> = (0..count)
            .map(|i| LIST + i * ENTRY)
            .map(|at| Entry {
                kind: number(at),
                part: number(at + 4),
                start: long(at + 8),
                len: long(at + 16),
                crc: number(at + 24),
            })
            .collect();
        for e in &entries {
            ensure!(
                e.start
                    .checked_add(e.len)
                    .is_some_and(|end| end <= map.len() as u64),
                "truncated graph section"
            );
        }
        Ok(Self { map, entries })
    }

    fn entry(&self, kind: Section, part: u32) -> Option<&Entry> {
        self.entries
            .iter()
            .find(|e| e.kind == kind as u32 && e.part == part)
    }

    pub(crate) fn find<T: Pod>(&self, kind: Section, part: u32) -> Result<Option<Table<T>>> {
        self.entry(kind, part)
            .map(|e| Table::mapped(&self.map, e.start as usize, e.len as usize))
            .transpose()
    }

    pub(crate) fn table<T: Pod>(&self, kind: Section) -> Result<Table<T>> {
        self.part(kind, 0)
    }

    fn part<T: Pod>(&self, kind: Section, part: u32) -> Result<Table<T>> {
        self.find(kind, part)?
            .with_context(|| format!("graph without {kind:?}"))
    }

    fn bytes(&self, e: &Entry) -> &[u8] {
        &self.map[e.start as usize..(e.start + e.len) as usize]
    }

    /// The bytes of a section that is decoded, not mapped, after checking them.
    fn checked(&self, kind: Section) -> Result<&[u8]> {
        let e = self
            .entry(kind, 0)
            .with_context(|| format!("graph without {kind:?}"))?;
        let bytes = self.bytes(e);
        ensure!(crc32fast::hash(bytes) == e.crc, "graph checksum mismatch");
        Ok(bytes)
    }
}

impl TagStore {
    fn write(&self, w: &mut Writer<'_>, kinds: [Section; 4]) -> Result<()> {
        w.table(kinds[0], 0, &self.ends)?;
        w.table(kinds[1], 0, &self.tags)?;
        w.table(kinds[2], 0, &self.pair_ends)?;
        w.table(kinds[3], 0, &self.bytes)
    }

    fn read(s: &Sections, kinds: [Section; 4]) -> Result<Self> {
        let mut store = Self::default();
        store.ends = s.table(kinds[0])?;
        store.tags = s.table(kinds[1])?;
        store.pair_ends = s.table(kinds[2])?;
        store.bytes = s.table(kinds[3])?;
        Ok(store)
    }
}

impl Cells {
    fn write(&self, w: &mut Writer<'_>) -> Result<()> {
        for (level, up) in self.up.iter().enumerate() {
            w.table(Section::CellsUp, level as u32, up)?;
        }
        for mode in crate::access::MODES {
            let overlay = &self.modes[mode as usize];
            for (level, l) in overlay.levels.iter().enumerate() {
                let part = part(mode, level);
                w.table(Section::CellRows, part, &l.rows)?;
                w.table(Section::CellEntries, part, &l.entries)?;
                w.table(Section::CellExits, part, &l.exits)?;
                w.table(Section::CellPrices, part, &l.prices)?;
            }
            let mode = mode as u32;
            w.table(Section::AreasByCell, mode, &overlay.areas_by_cell)?;
            w.table(Section::AreasByArea, mode, &overlay.areas_by_area)?;
        }
        Ok(())
    }

    /// `None` for a graph saved without cells.
    fn read(s: &Sections) -> Result<Option<Self>> {
        if s.entry(Section::CellRows, 0).is_none() {
            return Ok(None);
        }
        let mut cells = Self::default();
        while let Some(up) = s.find(Section::CellsUp, cells.up.len() as u32)? {
            cells.up.push(up);
        }
        for mode in crate::access::MODES {
            let levels = (0..=cells.up.len()).map(|level| {
                let part = part(mode, level);
                Ok(Level {
                    rows: s.part(Section::CellRows, part)?,
                    entries: s.part(Section::CellEntries, part)?,
                    exits: s.part(Section::CellExits, part)?,
                    prices: s.part(Section::CellPrices, part)?,
                })
            });
            cells.modes[mode as usize] = Overlay {
                levels: levels.collect::<Result<_>>()?,
                areas_by_cell: s.part(Section::AreasByCell, mode as u32)?,
                areas_by_area: s.part(Section::AreasByArea, mode as u32)?,
            };
        }
        Ok(Some(cells))
    }
}

const CLASSES: [Section; 4] = [
    Section::ClassEnds,
    Section::ClassTags,
    Section::ClassPairEnds,
    Section::ClassBytes,
];
const BARRIERS: [Section; 4] = [
    Section::BarrierEnds,
    Section::BarrierTags,
    Section::BarrierPairEnds,
    Section::BarrierBytes,
];

struct Previous {
    #[cfg(target_os = "linux")]
    source: File,
    sections: Sections,
}

impl Previous {
    /// A growing table can displace all later sections by a few pages. Clone the
    /// common prefix at the new offset before comparing against the old mapping.
    /// On a failed range clone, rewrite the entire attempted interval.
    fn align(
        &self,
        target: &File,
        kind: Section,
        part: u32,
        start: u64,
        size: u64,
    ) -> (u64, Option<u64>) {
        #[cfg(target_os = "linux")]
        if let Some(old) = self
            .sections
            .entries
            .iter()
            .find(|e| e.kind == kind as u32 && e.part == part)
            && old.start != start
        {
            let len = old.len.min(size) / PAGE as u64 * PAGE as u64;
            if len > 0 {
                let cloned = clone_range(&self.source, old.start, target, start, len);
                return (len, cloned.then_some(old.start));
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = (target, kind, part, start, size);
        (0, None)
    }
}

/// A failed clone may already have copied a prefix. Callers must write
/// the entire requested interval before publishing in that case.
#[cfg(target_os = "linux")]
fn clone_range(source: &File, offset: u64, target: &File, start: u64, len: u64) -> bool {
    use rustix::ioctl::{self, Opcode, Setter};
    use std::os::fd::AsRawFd;
    const CLONE: Opcode = linux_raw_sys::ioctl::FICLONERANGE as Opcode;
    // A zero length means through EOF to FICLONERANGE.
    debug_assert!(len > 0);
    let range = linux_raw_sys::general::file_clone_range {
        src_fd: i64::from(source.as_raw_fd()),
        src_offset: offset,
        src_length: len,
        dest_offset: start,
    };
    // SAFETY: Linux FICLONERANGE reads a file_clone_range through a
    // pointer. Both descriptors and the request live through the call.
    unsafe { ioctl::ioctl(target, Setter::<CLONE, _>::new(range)) }.is_ok()
}

fn clone_pages(target: &File, previous: Option<&Path>, limit: u64) -> Result<Option<Previous>> {
    #[cfg(target_os = "linux")]
    if let Some(path) = previous {
        let source = File::open(path)?;
        if source.metadata()?.len() <= limit
            && rustix::fs::ioctl_ficlone(target, &source).is_ok()
            && let Ok(sections) = Sections::read(&source)
        {
            return Ok(Some(Previous { source, sections }));
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (target, previous, limit);
    Ok(None)
}

impl Graph {
    /// Write to a private file in the same directory before publishing by rename.
    pub fn save(&self, path: &Path) -> Result<()> {
        self.save_revision(path, None, u64::MAX)
    }

    /// Save a new immutable graph, sharing identical pages with a previous version when the
    /// filesystem supports it. The limit is logical output bytes even when blocks are shared.
    pub fn save_revision(&self, path: &Path, previous: Option<&Path>, limit: u64) -> Result<()> {
        self.write_revision(path, previous, limit, false)
    }

    /// Check changed chunks after sync and validate all graph references before publication.
    pub fn save_checked_revision(&self, path: &Path, previous: &Path, limit: u64) -> Result<()> {
        self.write_revision(path, Some(previous), limit, true)
    }

    fn write_revision(
        &self,
        path: &Path,
        previous: Option<&Path>,
        limit: u64,
        verify: bool,
    ) -> Result<()> {
        ensure!(limit >= PAGE as u64, "graph store size limit exceeded");
        ensure!(
            self.data.format.is_none_or(|version| version > 2),
            "rebuild the graph from its PBF to save it in the current format"
        );
        let mut file = tempfile::Builder::new()
            .prefix(".rr-pending-")
            .tempfile_in(path.parent().unwrap_or(Path::new(".")))?;
        let previous = clone_pages(file.as_file(), previous, limit)?;
        file.as_file_mut().write_all(&[0; PAGE])?;
        let mut w = Writer {
            out: BufWriter::with_capacity(1 << 20, file.as_file_mut()),
            at: PAGE as u64,
            entries: Vec::new(),
            previous,
            verified: self.data.summaries.as_ref().and_then(|s| s.base.as_deref()),
            limit,
            shared: 0,
            from_scratch: 0,
            checks: Vec::new(),
            version: self.format_version().max(VERSION),
        };
        let meta = Meta {
            source_sha256: self.data.source_sha256,
            diagnostics: self.data.diagnostics.clone(),
            restrictions: u32::try_from(self.rules.len())?,
            by_place: self.by_place,
            default_rules: self.default_rules(),
            bounds: self.bounds,
        };
        w.section(Section::Meta, 0, &serde_json::to_vec(&meta)?)?;
        w.section(Section::Groups, 0, &self.groups)?;
        let mut rules = Vec::new();
        old::write_restrictions(&mut rules, &self.rules, false)?;
        w.section(Section::Restrictions, 0, &rules)?;
        drop(rules);
        if !self.data.connectivity.is_empty() {
            w.section(
                Section::Connectivity,
                0,
                &serde_json::to_vec(&self.data.connectivity)?,
            )?;
        }
        w.table(Section::BarrierUse, 0, &self.barrier_use)?;
        self.data.barriers.write(&mut w, BARRIERS)?;
        w.table(Section::RepeatedLights, 0, &self.repeated_lights)?;
        w.table(Section::Vertices, 0, &self.data.vertices)?;
        w.table(Section::Offsets, 0, &self.offsets)?;
        w.table(Section::Arcs, 0, &self.arcs)?;
        w.table(Section::Segments, 0, &self.data.segments)?;
        w.table(Section::Points, 0, &self.data.points)?;
        self.data.classes.write(&mut w, CLASSES)?;
        let index = self.index();
        w.chunks(
            Section::IndexBoxes,
            0,
            index.levels.iter().map(|level| &level[..]),
        )?;
        if let Some(ids) = &index.ids {
            w.table(Section::IndexIds, 0, ids)?;
        }
        for mode in crate::access::MODES {
            w.table(Section::Components, mode as u32, self.connected(mode))?;
        }
        if let Some(cells) = &self.cells {
            cells.write(&mut w)?;
        }
        if let Some(order) = &self.node_order {
            w.table(Section::NodeOrder, 0, order)?;
        }
        if let Some(order) = &self.way_order {
            w.table(Section::WayOrder, 0, order)?;
        }
        let edits = self.edits.encode();
        if !edits.is_empty() {
            w.section(Section::AdjacencyEdits, 0, &edits)?;
        }
        let cloned = w.previous.is_some();
        let checks = w.finish()?;
        file.as_file().sync_all()?;
        if verify {
            if cloned {
                self.check_revision(file.path(), &checks)?;
            } else {
                Self::verify(file.path())?;
            }
        }
        file.persist(path)?;
        Ok(())
    }

    fn check_revision(&self, path: &Path, checks: &[(u64, usize, u32)]) -> Result<()> {
        let map = map_file(&File::open(path)?)?;
        checks
            .par_iter()
            .try_for_each(|&(offset, len, crc)| -> Result<()> {
                let chunk = map
                    .get(offset as usize..)
                    .and_then(|b| b.get(..len))
                    .context("truncated graph revision")?;
                ensure!(
                    crc32fast::hash(chunk) == crc,
                    "graph revision checksum mismatch"
                );
                Ok(())
            })?;
        let graph = Self::open(path)?;
        let localized = self.check_changes(&graph)?;
        if !localized {
            graph.check_references()?;
            crate::turns::check(&graph, &graph.rules)?;
        }
        tracing::info!(
            localized,
            chunks = checks.len(),
            bytes = checks.iter().map(|c| c.1).sum::<usize>(),
            "verified changed graph chunks"
        );
        Ok(())
    }

    pub fn is_graph(path: &Path) -> Result<bool> {
        let mut file = File::open(path)?;
        let mut magic = [0; 8];
        Ok(file.read(&mut magic)? == 8 && &magic == MAGIC)
    }

    /// Open a graph without reading its tables: their pages are read as queries need them.
    /// Damage to a table goes unnoticed here, see [`Graph::verify`].
    pub fn open(path: &Path) -> Result<Self> {
        let opening = || format!("opening {}", path.display());
        let mut file = File::open(path).with_context(opening)?;
        let mut start = [0; 12];
        file.read_exact(&mut start).context("truncated graph")?;
        ensure!(&start[..8] == MAGIC, "expected rustroute graph");
        let version = u32::from_le_bytes(start[8..].try_into()?);
        if matches!(
            version,
            VERSION | PATCHED | STABLE | STABLE_VERTICES | INCREMENTAL
        ) {
            Self::from_sections(&Sections::read(&file)?, version)
        } else {
            Self::open_old(path)
        }
    }

    /// Open a graph after checking every byte and every reference between its tables.
    pub fn verify(path: &Path) -> Result<Self> {
        let graph = Self::open(path)?;
        if matches!(
            graph.format_version(),
            VERSION | PATCHED | STABLE | STABLE_VERTICES | INCREMENTAL
        ) {
            let sections = Sections::read(&File::open(path)?)?;
            sections.entries.par_iter().try_for_each(|e| {
                ensure!(
                    crc32fast::hash(sections.bytes(e)) == e.crc,
                    "graph checksum mismatch in section {}",
                    e.kind
                );
                Ok(())
            })?;
            graph.check_references()?;
            crate::turns::check(&graph, &graph.rules)?;
        }
        Ok(graph)
    }

    fn from_sections(s: &Sections, version: u32) -> Result<Self> {
        let meta: Meta = serde_json::from_slice(s.checked(Section::Meta)?)?;
        s.checked(Section::Groups)?;
        let mut rules = s.checked(Section::Restrictions)?;
        let rules = old::read_restrictions(&mut rules, meta.restrictions, false)?;
        let data = GraphBuilder {
            format: Some(version),
            source_sha256: meta.source_sha256,
            connectivity: if s.entry(Section::Connectivity, 0).is_some() {
                serde_json::from_slice(s.checked(Section::Connectivity)?)?
            } else {
                std::collections::BTreeMap::new()
            },
            diagnostics: meta.diagnostics,
            classes: TagStore::read(s, CLASSES)?,
            barriers: TagStore::read(s, BARRIERS)?,
            vertices: s.table::<Vertex>(Section::Vertices)?,
            segments: s.table::<Segment>(Section::Segments)?,
            points: s.table::<Coord>(Section::Points)?,
            ..GraphBuilder::default()
        };
        let (vertices, segments) = (data.vertices.len(), data.segments.len());
        let boxes = s
            .entry(Section::IndexBoxes, 0)
            .context("graph without a spatial index")?;
        let index = Index::stored(
            s.find(Section::IndexIds, 0)?,
            |first, count| {
                let size = size_of::<crate::spatial_index::Bounds>();
                ensure!(
                    ((first + count) * size) as u64 <= boxes.len,
                    "truncated spatial index"
                );
                Table::mapped(&s.map, boxes.start as usize + first * size, count * size)
            },
            segments,
        )?;
        let mut graph = Self {
            node_order: s.find(Section::NodeOrder, 0)?,
            way_order: s.find(Section::WayOrder, 0)?,
            groups: s.table::<Group>(Section::Groups)?.to_vec(),
            defaults: Default::default(),
            bounds: meta.bounds,
            data,
            edits: crate::reconstruct::Edits::default(),
            offsets: s.table(Section::Offsets)?,
            arcs: s.table::<ArcId>(Section::Arcs)?,
            turns: crate::turns::Turns::default(),
            rules,
            spatial: index.into(),
            by_place: meta.by_place,
            components: Default::default(),
            barrier_use: s.table::<BarrierUse>(Section::BarrierUse)?,
            repeated_lights: s.table(Section::RepeatedLights)?,
            cells: None,
        };
        ensure!(
            graph.offsets.len() == vertices + 1
                && graph.barrier_use.len() == graph.data.barriers.len()
                && [&graph.node_order]
                    .into_iter()
                    .flatten()
                    .all(|t| t.len() == vertices)
                && [&graph.way_order]
                    .into_iter()
                    .flatten()
                    .all(|t| t.len() == segments),
            "graph tables of different sizes"
        );
        if s.entry(Section::AdjacencyEdits, 0).is_some() {
            ensure!(
                graph.format_version() >= INCREMENTAL,
                "unexpected adjacency edits"
            );
            graph.edits = crate::reconstruct::Edits::decode(
                bytemuck::try_cast_slice(s.checked(Section::AdjacencyEdits)?)
                    .map_err(|_| anyhow::anyhow!("invalid adjacency encoding"))?,
                &graph,
            )?;
        }
        graph.turns = crate::turns::Turns::compile(&graph.rules)?;
        graph.resolve_defaults();
        if graph.default_rules() == meta.default_rules {
            for mode in crate::access::MODES {
                if let Some(ids) = s.find::<u32>(Section::Components, mode as u32)? {
                    ensure!(ids.len() == vertices, "graph tables of different sizes");
                    graph.components[mode as usize] = ids.into();
                }
            }
            graph.cells = Cells::read(s)?;
        } else {
            tracing::warn!(
                "the graph was built with other routing rules: rebuild it to open and route faster"
            );
            graph.bounds = search::Bounds::build(graph.segments(), &graph.data.classes);
        }
        Ok(graph)
    }

    fn valid_segment(&self, s: &Segment) -> bool {
        let vertices = self.vertices().len();
        let points = self.data.points.len();

        if s.retired() {
            let mut slot = *s;
            if self.format_version() >= INCREMENTAL {
                slot.span.way = 0;
            }
            return self.format_version() >= STABLE
                && bytemuck::bytes_of(&slot).iter().all(|&b| b == 0);
        }
        s.from.0.max(s.to.0) < vertices as u32
            && (self.format_version() < STABLE_VERTICES
                || (!self.vertices()[s.from.0 as usize].retired()
                    && !self.vertices()[s.to.0 as usize].retired()))
            && s.span.last > s.span.first
            && s.offset as usize + ((s.span.last - s.span.first) as usize) < points
            && s.class as usize <= self.data.classes.len()
            && s.group as usize <= self.groups.len()
    }

    fn valid_vertex(&self, i: usize) -> bool {
        let v = &self.vertices()[i];

        if v.retired() {
            return self.format_version() >= STABLE_VERTICES
                && v.pass == 128
                && (self.format_version() >= INCREMENTAL || v.node == 0)
                && v.barrier() == 0
                && v.cell == 0
                && self.outgoing(crate::VertexId(i as u32)).is_empty();
        }
        v.coord.valid() && v.barrier() as usize <= self.data.barriers.len()
    }

    fn valid_outgoing(&self, i: usize) -> bool {
        let v = crate::VertexId(i as u32);
        let row = self.outgoing(v);
        row.windows(2).all(|p| p[0] < p[1])
            && row.iter().all(|a| {
                self.segments()
                    .get(a.segment().0 as usize)
                    .is_some_and(|s| {
                        !s.retired() && s.enabled(a.reverse()) && s.ends(a.reverse()).0 == v
                    })
            })
    }

    fn valid_stores(&self) -> bool {
        let ascending = |ends: &[u32], last: usize| {
            ends.is_sorted() && ends.last().is_none_or(|&end| end as usize == last)
        };
        let inside = |rows: &[u32], len: usize| rows.par_iter().all(|&i| (i as usize) < len);
        [&self.data.classes, &self.data.barriers].iter().all(|t| {
            ascending(&t.ends, t.tags.len())
                && ascending(&t.pair_ends, t.bytes.len())
                && inside(&t.tags, t.pair_ends.len())
        })
    }

    /// Whether every number that points into another table points inside it.
    fn check_references(&self) -> Result<()> {
        let (vertices, segments) = (self.vertices().len(), self.segments().len());
        let stores = self.valid_stores();
        let inside = |rows: &[u32], len: usize| rows.par_iter().all(|&i| (i as usize) < len);
        let rows = self.segments().par_iter().all(|s| self.valid_segment(s));
        ensure!(
            self.offsets.first() == Some(&0)
                && self.offsets.is_sorted()
                && self.offsets.last().map(|&v| v as usize) == Some(self.arcs.len()),
            "invalid adjacency offsets"
        );
        let barriers = (0..vertices).into_par_iter().all(|i| self.valid_vertex(i));
        // Unique, correctly placed arcs and the total together also rule out
        // a missing override that would silently hide a new direction.
        let expected: usize = self
            .segments()
            .par_iter()
            .map(|s| usize::from(s.enabled(false)) + usize::from(s.enabled(true)))
            .sum();
        let arcs = expected == self.arc_count()
            && (0..vertices)
                .into_par_iter()
                .all(|i| self.valid_outgoing(i));
        let orders = [(&self.node_order, vertices), (&self.way_order, segments)]
            .into_iter()
            .all(|(order, len)| order.as_ref().is_none_or(|o| inside(o, len)));
        ensure!(
            stores
                && rows
                && barriers
                && arcs
                && orders
                && (self.format_version() >= PATCHED
                    || self.vertices().is_sorted_by_key(|v| v.cell))
                && self.vertices().iter().all(|v| (v.cell as usize) < vertices)
                && self.cells.as_ref().is_none_or(|c| c.fits(self)),
            "graph tables that do not fit each other"
        );
        Ok(())
    }
}
