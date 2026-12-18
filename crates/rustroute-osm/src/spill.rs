//! Fixed-width external sort for the node and way joins. The fan-in bounds open
//! files even with tiny runs. Only temporary files owned by this sort are deleted.
use anyhow::{Result, ensure};
use rayon::prelude::*;
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::Path;
use tempfile::{NamedTempFile, TempPath};

const FAN_IN: usize = 32;
type Rows<const N: usize> = Box<dyn Iterator<Item = Result<[i64; N]>>>;

#[derive(Default, Debug)]
pub(super) struct SpillStats {
    pub runs: u64,
    pub bytes: u64,
}

pub(super) struct Sort<'a, const N: usize> {
    dir: &'a Path,
    limit: usize,
    buffer: Vec<[i64; N]>,
    runs: Vec<TempPath>,
}

impl<'a, const N: usize> Sort<'a, N> {
    pub(super) fn new(dir: &'a Path, budget: usize) -> Self {
        Self {
            dir,
            limit: (budget / size_of::<[i64; N]>()).max(1),
            buffer: Vec::new(),
            runs: vec![],
        }
    }

    pub(super) fn push(&mut self, row: [i64; N], stats: &mut SpillStats) -> Result<()> {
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

    pub(super) fn finish(mut self, stats: &mut SpillStats) -> Result<Rows<N>> {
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
                merged.push(write_run(self.dir, merge::<N>(group)?, stats)?);
            }
            self.runs = merged;
        }
        merge(self.runs)
    }
}

fn write_run<const N: usize>(
    dir: &Path,
    rows: impl Iterator<Item = Result<[i64; N]>>,
    stats: &mut SpillStats,
) -> Result<TempPath> {
    let mut file = NamedTempFile::new_in(dir)?;
    let mut out = BufWriter::new(&mut file);
    for row in rows {
        for field in row? {
            out.write_all(&field.to_le_bytes())?;
        }
        stats.bytes += size_of::<[i64; N]>() as u64;
    }
    out.flush()?;
    drop(out);
    stats.runs += 1;
    Ok(file.into_temp_path())
}

fn read_row<const N: usize>(reader: &mut BufReader<File>) -> Result<Option<[i64; N]>> {
    if reader.fill_buf()?.is_empty() {
        return Ok(None);
    }
    let mut row = [0; N];
    for field in &mut row {
        let mut bytes = [0; 8];
        reader.read_exact(&mut bytes)?;
        *field = i64::from_le_bytes(bytes);
    }
    Ok(Some(row))
}

fn merge<const N: usize>(runs: Vec<TempPath>) -> Result<Rows<N>> {
    ensure!(runs.len() <= FAN_IN, "too many merge inputs");
    let mut readers = Vec::new();
    let mut heap = BinaryHeap::new();
    for (i, path) in runs.into_iter().enumerate() {
        let mut reader = BufReader::new(File::open(&path)?);
        if let Some(row) = read_row(&mut reader)? {
            heap.push(Reverse((row, i)));
        }
        readers.push((reader, path));
    }
    Ok(Box::new(std::iter::from_fn(move || {
        let Reverse((row, i)) = heap.pop()?;
        match read_row(&mut readers[i].0) {
            Ok(Some(next)) => heap.push(Reverse((next, i))),
            Err(e) => return Some(Err(e)),
            Ok(None) => (),
        }
        Some(Ok(row))
    })))
}
