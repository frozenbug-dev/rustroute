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
}

/// Rows in an unlinked temporary file. Under pressure the kernel writes pages back to it
/// instead of running out of memory.
pub(crate) struct Scratch<T> {
    file: File,
    map: MmapMut,
    len: usize,
    rows: PhantomData<T>,
}

/// A range of rows in a graph file.
pub(crate) struct Mapped<T: 'static> {
    /// Cut out and checked once, because a search looks up several rows per step. It only
    /// lives as long as `map`, so it never leaves this module with this lifetime.
    rows: &'static [T],
    map: Arc<Mmap>,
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
        }
    }
}

impl<T: Pod> Table<T> {
    /// An empty table that grows on the heap, or in `dir` when given.
    pub(crate) fn new_in(dir: Option<&Path>) -> Result<Self> {
        Ok(match dir {
            None => Self::default(),
            Some(dir) => Self::Scratch(Scratch::new(dir)?),
        })
    }

    /// Rows `bytes` of a graph file, whose offset must suit the row's alignment.
    pub(crate) fn mapped(map: &Arc<Mmap>, start: usize, bytes: usize) -> Result<Self> {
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
            map: Arc::clone(map),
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
            Self::Mapped(_) => anyhow::bail!("a table in a graph file cannot grow"),
        }
        Ok(())
    }

    /// Reserve once when the final size is known.
    pub(crate) fn reserve_exact(&mut self, len: usize) -> Result<()> {
        match self {
            Self::Heap(rows) => rows.try_reserve_exact(len)?,
            Self::Scratch(rows) => rows.reserve(rows.len + len)?,
            Self::Mapped(_) => (),
        }
        Ok(())
    }

    /// Say that the rows are about to be read from start to end. The kernel then fetches the next
    /// ones early, even when some are skipped, instead of page by page as they are touched.
    pub(crate) fn read_in_order(&self) -> Result<()> {
        match self {
            Self::Heap(_) => (),
            Self::Scratch(rows) => rows.map.advise(Advice::Sequential)?,
            Self::Mapped(table) => {
                let start = table.rows.as_ptr() as usize - table.map.as_ptr() as usize;
                let len = size_of_val(table.rows);
                table.map.advise_range(Advice::Sequential, start, len)?;
            }
        }
        Ok(())
    }

    /// Rows to change in place. A graph file is never written through its mapping: its rows
    /// are copied to the heap first.
    pub(crate) fn make_mut(&mut self) -> &mut [T] {
        if let Self::Mapped(_) = self {
            *self = Self::Heap(self.to_vec());
        }
        match self {
            Self::Heap(rows) => rows,
            Self::Scratch(rows) => {
                bytemuck::cast_slice_mut(&mut rows.map[..rows.len * size_of::<T>()])
            }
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

/// Map a published graph file.
pub(crate) fn map_file(file: &File) -> Result<Arc<Mmap>> {
    // SAFETY: graph files are published by rename and never written in place, so the mapped
    // inode keeps its contents even when a new graph replaces the path. Every bit pattern is a
    // valid row, so a file changed by something else can give wrong answers, or panic on an
    // index out of range, but not create an invalid value.
    Ok(Arc::new(unsafe { Mmap::map(file) }?))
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
        rows.make_mut()[0] = 9;
        assert_eq!(*rows, [9, 3]);
        assert_eq!(std::fs::read(&path).unwrap()[4], 2);
    }
}
