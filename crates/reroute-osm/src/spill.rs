//! External sort for the node and way joins. Sorted rows go to compressed blocks.
//! A run can span many files so a merge releases consumed space as it goes.
//! At most one file per input run is open at once.
use anyhow::{Result, ensure};
use lz4_flex::block::{compress_into, decompress_into, get_maximum_output_size};
use rayon::prelude::*;
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::Path;
use tempfile::{NamedTempFile, TempPath};

/// Maximum merge inputs and therefore open input files.
const FAN_IN: usize = 32;
/// At most 48 KiB of decoded rows per input for the wider of the two joins.
const BLOCK_ROWS: usize = 1024;
/// Aim for 32 MiB per temporary file, plus at most one compressed block.
const FILE_BYTES: usize = 32 << 20;
/// Buffer multiple small compressed blocks per system call.
const IO_BYTES: usize = 64 << 10;
type Run = Vec<Part>;
type Rows<const N: usize> = Box<dyn Iterator<Item = Result<[i64; N]>>>;

#[derive(Default, Debug)]
pub struct SpillStats {
    pub runs: u64,
    pub bytes: u64,
}

#[derive(Debug)]
pub struct Sort<'a, const N: usize> {
    dir: &'a Path,
    limit: usize,
    buffer: Vec<[i64; N]>,
    runs: Vec<Run>,
}

impl<'a, const N: usize> Sort<'a, N> {
    pub fn new(dir: &'a Path, budget: usize) -> Self {
        Self {
            dir,
            limit: (budget / size_of::<[i64; N]>()).max(1),
            buffer: Vec::new(),
            runs: vec![],
        }
    }

    pub fn push(&mut self, row: [i64; N], stats: &mut SpillStats) -> Result<()> {
        if self.buffer.len() == self.limit {
            self.flush(stats)?;
        }
        if self.buffer.len() == self.buffer.capacity() {
            let grow = self
                .buffer
                .len()
                .max(16)
                .min(self.limit - self.buffer.len());
            self.buffer.try_reserve_exact(grow)?;
        }
        self.buffer.push(row);
        Ok(())
    }

    fn flush(&mut self, stats: &mut SpillStats) -> Result<()> {
        self.buffer.par_sort_unstable();
        self.runs
            .push(write_run(self.dir, self.buffer.drain(..).map(Ok), stats)?);
        Ok(())
    }

    pub fn finish(mut self, stats: &mut SpillStats) -> Result<Rows<N>> {
        if self.runs.is_empty() {
            self.buffer.par_sort_unstable();
            return Ok(Box::new(self.buffer.into_iter().map(Ok)));
        }
        self.flush(stats)?;
        drop(self.buffer);
        while self.runs.len() > FAN_IN {
            let mut merged = Vec::new();
            while !self.runs.is_empty() {
                let group = self.runs.split_off(self.runs.len().saturating_sub(FAN_IN));
                if group.len() == 1 {
                    merged.extend(group);
                    break;
                }
                merged.push(write_run(self.dir, merge::<N>(group)?, stats)?);
            }
            self.runs = merged;
        }
        merge(self.runs)
    }
}

#[derive(Debug)]
struct Part {
    path: TempPath,
    /// Number of rows expected, so a truncated file never silently loses a block.
    rows: usize,
}

/// Put the same byte of each delta together. Most high bytes are constant across
/// a block, including in the packed latitude/longitude column. LZ4 can then
/// skip whole lanes. Wrapping arithmetic preserves the full signed ID range.
fn pack<const N: usize>(rows: &[[i64; N]], raw: &mut [u8]) {
    let n = rows.len();
    for (field, column) in raw.chunks_exact_mut(8 * n).enumerate() {
        let mut last = 0i64;
        for (i, row) in rows.iter().enumerate() {
            let delta = row[field].wrapping_sub(last);
            last = row[field];
            for (lane, byte) in delta.to_le_bytes().into_iter().enumerate() {
                column[lane * n + i] = byte;
            }
        }
    }
}

fn unpack<const N: usize>(raw: &[u8], rows: &mut [[i64; N]]) {
    let n = rows.len();
    for (field, column) in raw.chunks_exact(8 * n).enumerate() {
        let mut last = 0i64;
        for (i, row) in rows.iter_mut().enumerate() {
            let bytes = std::array::from_fn(|lane| column[lane * n + i]);
            last = last.wrapping_add(i64::from_le_bytes(bytes));
            row[field] = last;
        }
    }
}

/// One pair per writer or merge, shared by every input of a merge.
struct Buffers {
    raw: Vec<u8>,
    compressed: Vec<u8>,
}

impl Buffers {
    fn new<const N: usize>() -> Self {
        let len = BLOCK_ROWS * size_of::<[i64; N]>();
        Self {
            raw: vec![0; len],
            compressed: vec![0; get_maximum_output_size(len)],
        }
    }

    fn write<const N: usize>(&mut self, out: &mut impl Write, rows: &[[i64; N]]) -> Result<usize> {
        let raw = &mut self.raw[..size_of_val(rows)];
        pack(rows, raw);
        let len = compress_into(raw, &mut self.compressed)?;
        out.write_all(&u32::try_from(len)?.to_le_bytes())?;
        out.write_all(&crc32fast::hash(raw).to_le_bytes())?;
        out.write_all(&self.compressed[..len])?;
        Ok(8 + len)
    }

    fn read<const N: usize>(&mut self, input: &mut impl Read, rows: &mut [[i64; N]]) -> Result<()> {
        let mut word = [0; 4];
        input.read_exact(&mut word)?;
        let len = u32::from_le_bytes(word) as usize;
        ensure!(len <= self.compressed.len(), "oversized sort block");
        input.read_exact(&mut word)?;
        let compressed = &mut self.compressed[..len];
        input.read_exact(compressed)?;
        let raw = &mut self.raw[..size_of_val(rows)];
        ensure!(
            decompress_into(compressed, raw)? == raw.len()
                && crc32fast::hash(raw) == u32::from_le_bytes(word),
            "corrupt sort block"
        );
        unpack(raw, rows);
        Ok(())
    }
}

fn write_run<const N: usize>(
    dir: &Path,
    rows: impl Iterator<Item = Result<[i64; N]>>,
    stats: &mut SpillStats,
) -> Result<Run> {
    let mut run = Vec::new();
    let mut block = Vec::with_capacity(BLOCK_ROWS);
    let mut buffers = Buffers::new::<N>();
    let mut rows = rows.peekable();
    while rows.peek().is_some() {
        let mut file = NamedTempFile::new_in(dir)?;
        let mut out = BufWriter::with_capacity(IO_BYTES, file.as_file_mut());
        let mut bytes = 0;
        let mut count = 0;
        while bytes < FILE_BYTES && rows.peek().is_some() {
            block.clear();
            for row in rows.by_ref().take(BLOCK_ROWS) {
                block.push(row?);
            }
            bytes += buffers.write(&mut out, &block)?;
            count += block.len();
        }
        out.flush()?;
        drop(out);
        stats.bytes += bytes as u64;
        run.push(Part {
            path: file.into_temp_path(),
            rows: count,
        });
    }
    stats.runs += 1;
    Ok(run)
}

struct Reader<const N: usize> {
    parts: std::vec::IntoIter<Part>,
    file: Option<(BufReader<File>, Part)>,
    block: Vec<[i64; N]>,
    cursor: usize,
}

impl<const N: usize> Reader<N> {
    fn new(run: Run) -> Self {
        Self {
            parts: run.into_iter(),
            file: None,
            block: Vec::new(),
            cursor: 0,
        }
    }

    fn next(&mut self, buffers: &mut Buffers) -> Result<Option<[i64; N]>> {
        if self.cursor == self.block.len() {
            if self.file.is_none() {
                let Some(part) = self.parts.next() else {
                    return Ok(None);
                };
                let input = BufReader::with_capacity(IO_BYTES, File::open(&part.path)?);
                self.file = Some((input, part));
            }
            let (file, part) = self.file.as_mut().expect("opened above");
            self.block.resize(BLOCK_ROWS.min(part.rows), [0; N]);
            buffers.read(file, &mut self.block)?;
            part.rows -= self.block.len();
            if part.rows == 0 {
                // Both the descriptor and the temporary path go away now.
                self.file = None;
            }
            self.cursor = 0;
        }
        let row = self.block[self.cursor];
        self.cursor += 1;
        Ok(Some(row))
    }
}

fn merge<const N: usize>(runs: Vec<Run>) -> Result<Rows<N>> {
    ensure!(runs.len() <= FAN_IN, "too many merge inputs");
    let mut buffers = Buffers::new::<N>();
    let mut readers = Vec::new();
    let mut heap = BinaryHeap::new();
    for (i, run) in runs.into_iter().enumerate() {
        let mut reader = Reader::new(run);
        if let Some(row) = reader.next(&mut buffers)? {
            heap.push(Reverse((row, i)));
        }
        readers.push(reader);
    }
    Ok(Box::new(std::iter::from_fn(move || {
        let mut first = heap.peek_mut()?;
        let Reverse((row, i)) = *first;
        match readers[i].next(&mut buffers) {
            Ok(Some(next)) => *first = Reverse((next, i)),
            Err(error) => {
                // There can be no sorted continuation after losing an input.
                drop(first);
                heap.clear();
                readers.clear();
                return Some(Err(error));
            }
            Ok(None) => {
                std::collections::binary_heap::PeekMut::pop(first);
            }
        }
        Some(Ok(row))
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spills_and_multiple_merge_levels_preserve_signed_rows_and_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        let mut stats = SpillStats::default();
        let mut sort = Sort::new(dir.path(), 5 * size_of::<[i64; 6]>());
        let mut expected = Vec::new();
        for n in (0..401_i64).rev() {
            let row = [n % 11, n, i64::MIN + n, i64::MAX - n, -1, 1 << 48];
            expected.extend([row; 2]);
            sort.push(row, &mut stats).unwrap();
            sort.push(row, &mut stats).unwrap();
        }
        let sorted = sort
            .finish(&mut stats)
            .unwrap()
            .collect::<Result<Vec<_>>>()
            .unwrap();
        expected.sort_unstable();
        assert_eq!(expected, sorted);
        assert!(stats.runs > FAN_IN as u64);
        assert_eq!(dir.path().read_dir().unwrap().count(), 0);
    }

    #[test]
    fn a_merge_releases_a_file_before_reading_the_next_one() {
        let dir = tempfile::tempdir().unwrap();
        let mut stats = SpillStats::default();
        let mut run = Vec::new();
        let n = BLOCK_ROWS as i64 + 1;
        for start in [0, n] {
            let rows = (start..start + n).map(|id| Ok([id, i64::MIN, (id << 32) | id, 7]));
            run.extend(write_run(dir.path(), rows, &mut stats).unwrap());
        }
        assert!(stats.bytes < 2 * n as u64 * size_of::<[i64; 4]>() as u64);
        let first = run[0].path.to_path_buf();
        let last = run[1].path.to_path_buf();
        let mut rows = merge::<4>(vec![run]).unwrap();
        assert!(first.exists());
        for i in 0..n - 1 {
            assert_eq!(rows.next().unwrap().unwrap()[0], i);
        }
        assert!(!first.exists());
        assert!(last.exists());
        assert_eq!(rows.next().unwrap().unwrap()[0], n - 1);
        drop(rows);
        assert!(!last.exists());
    }

    #[test]
    fn a_truncated_or_corrupted_block_is_an_error() {
        let mut buffers = Buffers::new::<4>();
        let mut bytes = vec![];
        let row = [i64::MAX, i64::MIN, 0, 7];
        buffers.write(&mut bytes, &[row]).unwrap();
        let mut result = [[0; 4]];
        buffers.read(&mut &bytes[..], &mut result).unwrap();
        assert_eq!(result, [row]);
        assert!(
            buffers
                .read(&mut &bytes[..bytes.len() - 1], &mut result)
                .is_err()
        );
        bytes[4] ^= 1;
        assert!(buffers.read(&mut &bytes[..], &mut result).is_err());
        bytes[..4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(buffers.read(&mut &bytes[..], &mut result).is_err());
    }

    #[test]
    fn a_failed_merge_stops_and_releases_all_remaining_files() {
        let dir = tempfile::tempdir().unwrap();
        let mut stats = SpillStats::default();
        let mut part = |id| write_run(dir.path(), [Ok([id])].into_iter(), &mut stats).unwrap();
        let mut run = part(0);
        run.extend(part(1));
        run.extend(part(2));
        std::fs::write(&run[1].path, []).unwrap();
        let mut rows = merge::<1>(vec![run, part(3)]).unwrap();
        assert!(rows.next().unwrap().is_err());
        assert!(rows.next().is_none());
        assert_eq!(dir.path().read_dir().unwrap().count(), 0);
    }
}
