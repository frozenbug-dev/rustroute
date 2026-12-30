//! The graph's fixed-width tables: on the heap, in a scratch file while a big graph is built, or
//! read straight from a graph file. Everything else sees a slice.
//!
//! A mapped table costs no memory of its own. The kernel reads the pages a query touches, keeps
//! them while there is room and drops them when there is not, so a graph can be larger than RAM.
use anyhow::{Context, Result};
use bytemuck::Pod;
use memmap2::{Advice, Mmap, MmapMut};
use std::{fs::File, marker::PhantomData, ops::Deref, path::Path, sync::Arc};

// Rows are stored as they are in memory. Every supported platform is little endian.
const _: () = assert!(cfg!(target_endian = "little"));

pub(crate) enum Table<T: 'static> {
    Heap(Vec<T>),
    Scratch(Scratch<T>),
    Mapped(Mapped<T>),
    Private(MmapMut, Option<Origin>),
}

/// Rows in an unlinked temporary file. Under pressure the kernel writes pages back to it
/// instead of running out of memory.
pub(crate) struct Scratch<T> {
    file: File,
    map: MmapMut,
    len: usize,
    rows: PhantomData<T>,
    origin: Option<Origin>,
}

/// A range of rows in a graph file.
pub(crate) struct Mapped<T: 'static> {
    /// Cut out and checked once, because a search looks up several rows per step. It only
    /// lives as long as `map`, so it never leaves this module with this lifetime.
    rows: &'static [T],
    origin: Origin,
}

/// Exact prefix inherited from an immutable graph. Every mutable access
/// either records the affected pages or discards the proof of inheritance.
#[derive(Clone)]
pub(super) struct Origin {
    pub(super) map: Arc<Mapping>,
    pub(super) start: usize,
    pub(super) bytes: usize,
    pub(super) edits: Vec<std::ops::Range<usize>>,
}

impl Origin {
    /// A single insertion can shift gigabytes of packed rows. Store and
    /// sort just the edited ranges, visiting each inherited page once.
    pub(super) fn pages(&self, width: usize) -> impl Iterator<Item = usize> {
        use crate::storage::PAGE;
        let mut spans: Vec<_> = self
            .edits
            .iter()
            .map(|range| {
                (
                    range.start * width / PAGE,
                    (range.end * width).div_ceil(PAGE),
                )
            })
            .collect();
        spans.sort_unstable();
        let mut next = 0;
        spans.into_iter().flat_map(move |(start, end)| {
            let range = start.max(next)..end;
            next = next.max(end);
            range
        })
    }
}

impl<T: 'static> Default for Table<T> {
    fn default() -> Self {
        Self::Heap(Vec::new())
    }
}

impl<T: 'static> From<Vec<T>> for Table<T> {
    fn from(rows: Vec<T>) -> Self {
        Self::Heap(rows)
    }
}

impl<T: Pod> FromIterator<T> for Table<T> {
    fn from_iter<I: IntoIterator<Item = T>>(rows: I) -> Self {
        Self::Heap(rows.into_iter().collect())
    }
}

impl<T: 'static> std::fmt::Debug for Table<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (kind, len) = match self {
            Self::Heap(rows) => ("heap", rows.len()),
            Self::Scratch(rows) => ("scratch", rows.len),
            Self::Mapped(table) => ("mapped", table.rows.len()),
            Self::Private(map, _) => ("private", map.len() / size_of::<T>()),
        };
        write!(f, "Table({kind}, {len} rows)")
    }
}

impl<T: Pod> Deref for Table<T> {
    type Target = [T];

    fn deref(&self) -> &[T] {
        match self {
            Self::Heap(rows) => rows,
            Self::Scratch(rows) => bytemuck::cast_slice(&rows.map[..rows.len * size_of::<T>()]),
            Self::Mapped(table) => table.rows,
            Self::Private(map, _) => bytemuck::cast_slice(map),
        }
    }
}

impl<T: Pod> Table<T> {
    pub(super) fn origin(&self) -> Option<&Origin> {
        match self {
            Self::Mapped(t) => Some(&t.origin),
            Self::Scratch(t) => t.origin.as_ref(),
            Self::Private(_, source) => source.as_ref(),
            Self::Heap(_) => None,
        }
    }

    #[cfg(target_os = "linux")]
    pub(super) fn scratch_file(&self) -> Option<&File> {
        if let Self::Scratch(rows) = self {
            Some(&rows.file)
        } else {
            None
        }
    }

    fn tracking(&mut self) -> Option<&mut Option<Origin>> {
        match self {
            Self::Scratch(t) => Some(&mut t.origin),
            Self::Private(_, source) => Some(source),
            _ => None,
        }
    }

    /// Keep a bounded record of which original pages may need publishing.
    pub(crate) fn edit_range(&mut self, range: std::ops::Range<usize>) -> Result<&mut [T]> {
        self.privatize()?;
        if let Some(track) = self.tracking()
            && let Some(source) = track
        {
            if source.edits.len() >= 1 << 17 {
                *track = None;
            } else if range.start * size_of::<T>() < source.bytes && !range.is_empty() {
                source
                    .edits
                    .push(range.start..range.end.min(source.bytes / size_of::<T>()));
            }
        }
        Ok(&mut self.mutable()[range])
    }

    /// An empty table that grows on the heap, or in `dir` when given.
    pub(crate) fn new_in(dir: Option<&Path>) -> Result<Self> {
        Ok(match dir {
            None => Self::default(),
            Some(dir) => Self::Scratch(Scratch::new(dir)?),
        })
    }

    /// Rows `bytes` of a graph file, whose offset must suit the row's alignment.
    pub(crate) fn mapped(map: &Arc<Mapping>, start: usize, bytes: usize) -> Result<Self> {
        let end = start.checked_add(bytes).context("graph section overflow")?;
        let raw = map.get(start..end).context("truncated graph section")?;
        let rows = bytemuck::try_cast_slice::<u8, T>(raw)
            .map_err(|e| anyhow::anyhow!("misaligned graph section: {e}"))?;
        // SAFETY: the rows lie in the mapping, which stays at its address and is only unmapped
        // when the last `Arc` to it is dropped. The table holds one for as long as the rows, and
        // `deref` hands them out for no longer than the table is borrowed.
        let rows = unsafe { std::slice::from_raw_parts(rows.as_ptr(), rows.len()) };
        Ok(Self::Mapped(Mapped {
            rows,
            origin: Origin {
                map: Arc::clone(map),
                start,
                bytes,
                edits: Vec::new(),
            },
        }))
    }

    pub(crate) fn push(&mut self, row: T) -> Result<()> {
        self.extend(&[row])
    }

    pub(crate) fn extend(&mut self, new: &[T]) -> Result<()> {
        match self {
            Self::Heap(rows) => {
                rows.try_reserve(new.len())?;
                rows.extend_from_slice(new);
            }
            Self::Scratch(rows) => {
                rows.reserve(rows.len + new.len())?;
                let size = size_of::<T>();
                let end = rows.len + new.len();
                rows.map[rows.len * size..end * size].copy_from_slice(bytemuck::cast_slice(new));
                rows.len = end;
            }
            Self::Mapped(_) | Self::Private(..) => {
                anyhow::bail!("a table in a graph file cannot grow")
            }
        }
        Ok(())
    }

    /// Shorten a newly constructed table. A subsequent append can overwrite
    /// bytes inherited from the source without going through `edit_range`.
    pub(super) fn truncate(&mut self, len: usize) -> Result<()> {
        anyhow::ensure!(len <= self.len(), "cannot grow by truncating a table");
        match self {
            Self::Heap(rows) => rows.truncate(len),
            Self::Scratch(rows) => {
                if rows
                    .origin
                    .as_ref()
                    .is_some_and(|s| len * size_of::<T>() < s.bytes)
                {
                    rows.origin = None;
                }
                rows.len = len;
            }
            Self::Mapped(_) | Self::Private(..) => anyhow::bail!("cannot truncate a mapped table"),
        }
        Ok(())
    }

    /// Reserve once when the final size is known.
    pub(crate) fn reserve_exact(&mut self, len: usize) -> Result<()> {
        match self {
            Self::Heap(rows) => rows.try_reserve_exact(len)?,
            Self::Scratch(rows) => rows.reserve(rows.len + len)?,
            Self::Mapped(_) | Self::Private(..) => (),
        }
        Ok(())
    }

    /// Say that the rows are about to be read from start to end. The kernel then fetches the next
    /// ones early, even when some are skipped, instead of page by page as they are touched.
    pub(crate) fn read_in_order(&self) -> Result<()> {
        match self {
            Self::Heap(_) => (),
            Self::Private(map, _) => map.advise(Advice::Sequential)?,
            Self::Scratch(rows) => rows.map.advise(Advice::Sequential)?,
            Self::Mapped(table) => {
                let start = table.rows.as_ptr() as usize - table.origin.map.as_ptr() as usize;
                let len = size_of_val(table.rows);
                table
                    .origin
                    .map
                    .advise_range(Advice::Sequential, start, len)?;
            }
        }
        Ok(())
    }

    fn owned(&mut self, additional: usize) -> Result<&mut Vec<T>> {
        if !matches!(self, Self::Heap(_)) {
            let mut rows = Vec::new();
            rows.try_reserve_exact(self.len().saturating_add(additional.max(4096)))?;
            rows.extend_from_slice(self);
            *self = Self::Heap(rows);
        }
        let Self::Heap(rows) = self else {
            unreachable!()
        };
        Ok(rows)
    }

    pub(super) fn append_owned(&mut self, rows: &[T]) -> Result<()> {
        let target = self.owned(rows.len())?;
        target.try_reserve(rows.len())?;
        target.extend_from_slice(rows);
        Ok(())
    }

    /// Reconstruct rows over a private copy of the old section, keeping the
    /// logical length at zero until each row has been checked. Linux can share
    /// aligned extents. Return the number of complete rows copied by the kernel.
    pub(super) fn seed(&mut self, source: &Self) -> Result<usize> {
        #[cfg(target_os = "linux")]
        if let (Self::Scratch(out), Self::Mapped(input)) = (self, source) {
            out.origin = None;
            out.reserve(input.rows.len())?;
            let mut start =
                (input.rows.as_ptr() as usize - input.origin.map.as_ptr() as usize) as u64;
            let mut end = 0;
            let bytes = size_of_val(input.rows);
            while (end as usize) < bytes {
                let left = bytes - end as usize;
                match rustix::fs::copy_file_range(
                    &input.origin.map.file,
                    Some(&mut start),
                    &out.file,
                    Some(&mut end),
                    left,
                ) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => (),
                }
            }
            return Ok(end as usize / size_of::<T>());
        }
        #[cfg(not(target_os = "linux"))]
        let _ = source;
        Ok(0)
    }

    /// Fill any suffix left by a partial kernel copy or a different filesystem.
    pub(super) fn copy_prefix(&mut self, source: &Self) -> Result<()> {
        let copied = self.seed(source)?;
        if let Self::Scratch(out) = self {
            out.len = copied;
        }
        self.extend(&source[copied..])?;
        if let Self::Scratch(out) = self {
            out.origin = source.origin().cloned();
        }
        Ok(())
    }

    /// Avoid dirtying a shared extent when the reconstructed row is identical.
    pub(super) fn push_checked(&mut self, row: T) -> Result<()> {
        if let Self::Scratch(out) = self {
            let at = out.len * size_of::<T>();
            if out.map.get(at..at + size_of::<T>()) == Some(bytemuck::bytes_of(&row)) {
                out.len += 1;
                return Ok(());
            }
        }
        self.push(row)
    }

    /// Share the checked read-only section until either graph needs to edit it.
    pub(super) fn share_mapping(&self) -> Option<Self> {
        let Self::Mapped(table) = self else {
            return None;
        };
        Some(Self::Mapped(Mapped {
            rows: table.rows,
            origin: table.origin.clone(),
        }))
    }

    /// A sparse update gets a private mapping of this section. Only pages that
    /// actually change consume anonymous memory, and none go to the scratch disk.
    pub(crate) fn edit(&mut self) -> Result<&mut [T]> {
        self.privatize()?;
        Ok(self.make_mut())
    }

    fn privatize(&mut self) -> Result<()> {
        if let Self::Mapped(table) = self
            && !table.rows.is_empty()
        {
            let offset = table.rows.as_ptr() as usize - table.origin.map.as_ptr() as usize;
            let mut options = memmap2::MmapOptions::new();
            options.offset(offset as u64).len(size_of_val(table.rows));
            // SAFETY: the retained handle denotes the same immutable published inode
            // as the checked section. Writes are private to this new mapping.
            let map = unsafe { options.map_copy(&table.origin.map.file) }?;
            *self = Self::Private(map, Some(table.origin.clone()));
        }
        Ok(())
    }

    /// Rows to change in place. A graph file is never written through its mapping: its rows
    /// are copied to the heap first.
    pub(crate) fn make_mut(&mut self) -> &mut [T] {
        if let Some(source) = self.tracking() {
            *source = None;
        }
        self.mutable()
    }

    fn mutable(&mut self) -> &mut [T] {
        if let Self::Mapped(_) = self {
            *self = Self::Heap(self.to_vec());
        }
        match self {
            Self::Heap(rows) => rows,
            Self::Scratch(rows) => {
                bytemuck::cast_slice_mut(&mut rows.map[..rows.len * size_of::<T>()])
            }
            Self::Private(map, _) => bytemuck::cast_slice_mut(map),
            Self::Mapped(_) => unreachable!("copied above"),
        }
    }
}

impl<T: Pod> Scratch<T> {
    fn new(dir: &Path) -> Result<Self> {
        let file = tempfile::tempfile_in(dir)
            .with_context(|| format!("creating a scratch file in {}", dir.display()))?;
        file.set_len(1 << 16)?;
        Ok(Self {
            map: map_scratch(&file)?,
            file,
            len: 0,
            rows: PhantomData,
            origin: None,
        })
    }

    fn reserve(&mut self, rows: usize) -> Result<()> {
        let bytes = rows
            .checked_mul(size_of::<T>())
            .context("table size overflow")?;
        if bytes > self.map.len() {
            // The file stays sparse, so growing by half costs address space, not disk.
            let len = bytes.max(self.map.len() / 2 * 3).next_multiple_of(1 << 16);
            self.file.set_len(len as u64)?;
            self.map = map_scratch(&self.file)?;
        }
        Ok(())
    }
}

fn map_scratch(file: &File) -> Result<MmapMut> {
    // SAFETY: the file is unlinked and its only handle is private to the table, so no other
    // process can truncate or change it while it is mapped.
    Ok(unsafe { MmapMut::map_mut(file) }?)
}

#[cfg(target_os = "linux")]
#[derive(PartialEq, Eq)]
struct Identity(u64, u64, u64, i64, i64);

#[cfg(target_os = "linux")]
fn identity(file: &File) -> Result<Identity> {
    use std::os::unix::fs::MetadataExt;
    let m = file.metadata()?;
    Ok(Identity(
        m.dev(),
        m.ino(),
        m.len(),
        m.ctime(),
        m.ctime_nsec(),
    ))
}

pub(crate) struct Mapping {
    #[cfg(target_os = "linux")]
    id: Identity,
    map: Mmap,
    file: File,
}
impl Mapping {
    pub(super) fn same_revision(&self, other: &Self) -> bool {
        #[cfg(target_os = "linux")]
        {
            self.id == other.id
        }
        #[cfg(not(target_os = "linux"))]
        {
            std::ptr::eq(self, other)
        }
    }
}

impl Deref for Mapping {
    type Target = Mmap;
    fn deref(&self) -> &Mmap {
        &self.map
    }
}

/// Map a published graph file.
pub(crate) fn map_file(file: &File) -> Result<Arc<Mapping>> {
    // SAFETY: graph files are published by rename and never written in place, so the mapped
    // inode keeps its contents even when a new graph replaces the path. Every bit pattern is a
    // valid row, so a file changed by something else can give wrong answers, or panic on an
    // index out of range, but not create an invalid value.
    let map = unsafe { Mmap::map(file) }?;
    Ok(Arc::new(Mapping {
        map,
        file: file.try_clone()?,
        #[cfg(target_os = "linux")]
        id: identity(file)?,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scratch_tables_grow_and_change_like_heap_tables() {
        let dir = tempfile::tempdir().unwrap();
        let mut heap = Table::<u64>::new_in(None).unwrap();
        let mut scratch = Table::<u64>::new_in(Some(dir.path())).unwrap();
        for table in [&mut heap, &mut scratch] {
            assert!(table.is_empty());
            for i in 0..40_000 {
                table.push(i).unwrap();
            }
            table.extend(&[7; 3]).unwrap();
            table.make_mut()[1] = 9;
        }
        assert_eq!(*heap, *scratch);
        assert_eq!(
            (scratch[1], scratch[39_999], scratch.len()),
            (9, 39_999, 40_003)
        );
    }

    #[test]
    fn seeded_rows_can_change_shrink_and_grow_without_writing_the_source() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("original");
        let input: Vec<u32> = (0..20_000).collect();
        std::fs::write(&path, bytemuck::cast_slice(&input)).unwrap();
        let map = map_file(&File::open(&path).unwrap()).unwrap();
        let source = Table::<u32>::mapped(&map, 4096, 70_004).unwrap();
        for n in [500, 35_000] {
            let mut output = Table::new_in(Some(dir.path())).unwrap();
            output.seed(&source).unwrap();
            assert!(output.is_empty());
            for i in 0..n {
                output
                    .push_checked(if i == 42 { 0 } else { i + 1024 })
                    .unwrap();
            }
            assert_eq!(output.len(), n as usize);
            assert_eq!(output[42], 0);
            assert_eq!(output[n as usize - 1], n + 1023);
        }
        assert_eq!(&*source, &input[1024..18_525]);
    }

    #[test]
    fn a_mapped_section_is_checked_and_never_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rows");
        std::fs::write(&path, bytemuck::cast_slice(&[1u32, 2, 3, 4])).unwrap();
        let map = map_file(&File::open(&path).unwrap()).unwrap();
        let mut rows = Table::<u32>::mapped(&map, 4, 8).unwrap();
        assert_eq!(*rows, [2, 3]);
        assert!(Table::<u32>::mapped(&map, 2, 8).is_err());
        assert!(Table::<u32>::mapped(&map, 0, 6).is_err());
        assert!(Table::<u32>::mapped(&map, 8, 12).is_err());
        assert!(rows.push(5).is_err());
        rows.edit().unwrap()[0] = 9;
        assert_eq!(*rows, [9, 3]);
        assert_eq!(std::fs::read(&path).unwrap()[4], 2);
    }
}
