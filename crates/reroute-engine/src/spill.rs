//! Fixed-width external sort for the node and way joins. The fan-in bounds open
//! files even with tiny runs. Only temporary files owned by this sort are deleted.
use anyhow::{Result, ensure};
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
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
pub struct SpillStats {
    pub runs: u64,
    pub bytes: u64,
}

#[derive(Debug)]
pub struct Sort<'a, const N: usize, const PACKED: bool = false> {
    dir: &'a Path,
    limit: usize,
    buffer: Vec<[i64; N]>,
    runs: Vec<TempPath>,
}

impl<'a, const N: usize, const PACKED: bool> Sort<'a, N, PACKED> {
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
        self.runs.push(write_run::<N, PACKED>(
            self.dir,
            self.buffer.drain(..).map(Ok),
            stats,
        )?);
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
                merged.push(write_run::<N, PACKED>(
                    self.dir,
                    merge::<N, PACKED>(group)?,
                    stats,
                )?);
            }
            self.runs = merged;
        }
        merge::<N, PACKED>(self.runs)
    }
}

fn write_run<const N: usize, const PACKED: bool>(
    dir: &Path,
    rows: impl Iterator<Item = Result<[i64; N]>>,
    stats: &mut SpillStats,
) -> Result<TempPath> {
    let mut file = NamedTempFile::new_in(dir)?;
    if PACKED {
        // Consecutive sorted pairs usually differ by only a few IDs.
        let mut out = BufWriter::new(GzEncoder::new(&mut file, Compression::fast()));
        let mut prev = [0i64; N];
        for row in rows {
            for (last, v) in prev.iter_mut().zip(row?) {
                let d = v.wrapping_sub(*last);
                *last = v;
                let mut n = ((d << 1) ^ (d >> 63)) as u64;
                while n >= 128 {
                    out.write_all(&[n as u8 | 128])?;
                    n >>= 7;
                }
                out.write_all(&[n as u8])?;
            }
        }
        out.into_inner()
            .map_err(std::io::IntoInnerError::into_error)?
            .finish()?;
    } else {
        let mut out = BufWriter::new(&mut file);
        for row in rows {
            for field in row? {
                out.write_all(&field.to_le_bytes())?;
            }
        }
        out.flush()?;
    }
    stats.bytes += file.as_file().metadata()?.len();
    stats.runs += 1;
    Ok(file.into_temp_path())
}

struct Run<const N: usize> {
    reader: BufReader<Box<dyn Read>>,
    prev: [i64; N],
}
impl<const N: usize> Run<N> {
    fn next<const PACKED: bool>(&mut self) -> Result<Option<[i64; N]>> {
        if self.reader.fill_buf()?.is_empty() {
            return Ok(None);
        }
        for field in &mut self.prev {
            if PACKED {
                let mut value = 0;
                for shift in (0..64).step_by(7) {
                    let mut b = [0];
                    self.reader.read_exact(&mut b)?;
                    value |= u64::from(b[0] & 127) << shift;
                    if b[0] < 128 {
                        break;
                    }
                    ensure!(shift < 63, "invalid delta");
                }
                *field = field.wrapping_add(((value >> 1) as i64) ^ -((value & 1) as i64));
            } else {
                let mut b = [0; 8];
                self.reader.read_exact(&mut b)?;
                *field = i64::from_le_bytes(b);
            }
        }
        Ok(Some(self.prev))
    }
}
fn merge<const N: usize, const PACKED: bool>(runs: Vec<TempPath>) -> Result<Rows<N>> {
    ensure!(runs.len() <= FAN_IN, "too many merge inputs");
    let mut readers = Vec::new();
    let mut heap = BinaryHeap::new();
    for (i, path) in runs.into_iter().enumerate() {
        let f = File::open(&path)?;
        let input: Box<dyn Read> = if PACKED {
            Box::new(GzDecoder::new(f))
        } else {
            Box::new(f)
        };
        let mut reader = Run {
            reader: BufReader::new(input),
            prev: [0; N],
        };
        if let Some(row) = reader.next::<PACKED>()? {
            heap.push(Reverse((row, i)));
        }
        readers.push((reader, path));
    }
    Ok(Box::new(std::iter::from_fn(move || {
        let Reverse((row, i)) = heap.pop()?;
        match readers[i].0.next::<PACKED>() {
            Ok(Some(next)) => heap.push(Reverse((next, i))),
            Err(e) => return Some(Err(e)),
            Ok(None) => (),
        }
        Some(Ok(row))
    })))
}
