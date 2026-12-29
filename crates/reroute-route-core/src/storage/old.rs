//! Readers for graphs built before RR v4: v3, v2 (no traffic lights or stop signs) and the static
//! v1. A stream of rows with a CRC of everything before the trailer. Everything derived from
//! them is worked out again on open and kept in memory.
use crate::{ArcId, Coord, Diagnostics, Graph, GraphBuilder, Restriction, Span, VertexId};
use anyhow::{Context, Result, ensure};
use std::fs::File;
use std::io::{self, BufReader, Read, Write};
use std::path::Path;

use super::MAGIC;
const VERSION: u32 = 3;
const MAX_RECORD: u32 = 1 << 20;

// Only interned tag sets and sparse conditional records use length-prefixed JSON.
pub(super) fn write_record(w: &mut impl Write, value: &impl serde::Serialize) -> Result<()> {
    let buf = serde_json::to_vec(value)?;
    let len = u32::try_from(buf.len())?;
    ensure!(len <= MAX_RECORD, "oversized graph record");
    w.write_all(&len.to_le_bytes())?;
    w.write_all(&buf)?;
    Ok(())
}

fn record<T: serde::de::DeserializeOwned>(r: &mut impl Read) -> Result<T> {
    let len = number(r)?;
    ensure!(len <= MAX_RECORD, "oversized graph record");
    let mut buf = vec![0; len as usize];
    r.read_exact(&mut buf)?;
    Ok(serde_json::from_slice(&buf)?)
}

struct Checked<T> {
    stream: T,
    hash: crc32fast::Hasher,
}
impl<T: Read> Read for Checked<T> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.stream.read(buf)?;
        self.hash.update(&buf[..n]);
        Ok(n)
    }
}
#[cfg(test)]
impl<T: Write> Write for Checked<T> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.stream.write(buf)?;
        self.hash.update(&buf[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}
fn bytes<const N: usize>(r: &mut impl Read) -> io::Result<[u8; N]> {
    let mut b = [0; N];
    r.read_exact(&mut b)?;
    Ok(b)
}
fn number(r: &mut impl Read) -> io::Result<u32> {
    Ok(u32::from_le_bytes(bytes(r)?))
}
fn coord(r: &mut impl Read) -> io::Result<Coord> {
    Ok(Coord {
        lat_e7: i32::from_le_bytes(bytes(r)?),
        lon_e7: i32::from_le_bytes(bytes(r)?),
    })
}
#[cfg(test)]
fn write_coord(w: &mut impl Write, c: Coord) -> io::Result<()> {
    w.write_all(&c.lat_e7.to_le_bytes())?;
    w.write_all(&c.lon_e7.to_le_bytes())
}

impl Graph {
    pub(super) fn open_old(path: &Path) -> Result<Self> {
        let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
        let size = file
            .metadata()?
            .len()
            .checked_sub(4)
            .context("truncated graph")?;
        let mut stream = Checked {
            stream: file.take(size),
            hash: crc32fast::Hasher::new(),
        };
        let mut r = BufReader::new(&mut stream);
        ensure!(&bytes::<8>(&mut r)? == MAGIC, "expected rustroute graph");
        let version = number(&mut r)?;
        ensure!(
            matches!(version, 1 | 2 | VERSION),
            "unsupported graph version {version}"
        );
        let mut b = GraphBuilder {
            format: Some(version),
            source_sha256: bytes(&mut r)?,
            diagnostics: Diagnostics {
                missing_refs: u64::from_le_bytes(bytes(&mut r)?),
                conditional_objects: u64::from_le_bytes(bytes(&mut r)?),
                unresolved_restrictions: u64::from_le_bytes(bytes(&mut r)?),
                unsupported_restrictions: u64::from_le_bytes(bytes(&mut r)?),
            },
            ..GraphBuilder::default()
        };
        let vertices = number(&mut r)?;
        let segments = number(&mut r)?;
        let rules = number(&mut r)?;
        ensure!(
            88 + 17 * u64::from(vertices) + 28 * u64::from(segments) + 22 * u64::from(rules)
                <= size,
            "impossible graph counts"
        );
        if version != 1 {
            for _ in 0..number(&mut r)? {
                b.add_class(&record(&mut r)?)?;
            }
            for _ in 0..number(&mut r)? {
                b.contextual_node(i64::from_le_bytes(bytes(&mut r)?), &record(&mut r)?)?;
            }
        }
        // The remaining payload bounds the number of interior coordinates. Reserve
        // once so growing a continent's shape table never needs two copies. Extra
        // speed rows and turn records only make the estimate a little larger.
        let remaining = r.get_ref().stream.limit() + r.buffer().len() as u64;
        let fixed = 17 * u64::from(vertices) + 28 * u64::from(segments) + 22 * u64::from(rules);
        let variable = remaining
            .checked_sub(fixed)
            .context("truncated graph tables")?;
        let points = 2 * u64::from(segments) + variable / 8;
        b.points
            .reserve_exact(points.min(b.limits.shape_points) as usize)?;
        b.vertices.reserve_exact(vertices as usize)?;
        b.segments.reserve_exact(segments as usize)?;
        for _ in 0..vertices {
            b.vertex(
                i64::from_le_bytes(bytes(&mut r)?),
                coord(&mut r)?,
                bytes::<1>(&mut r)?[0],
            )?;
        }
        let mut interior = Vec::new();
        for _ in 0..segments {
            let span = Span {
                way: i64::from_le_bytes(bytes(&mut r)?),
                first: number(&mut r)?,
                last: number(&mut r)?,
            };
            ensure!(span.last > span.first, "invalid source span");
            let from = VertexId(number(&mut r)?);
            let to = VertexId(number(&mut r)?);
            let class = if version == 1 { 0 } else { number(&mut r)? };
            let speeds = if class == 0 {
                Some([bytes(&mut r)?, bytes(&mut r)?])
            } else {
                None
            };
            interior.clear();
            for _ in 1..span.last - span.first {
                interior.push(coord(&mut r)?);
            }
            if let Some(speeds) = speeds {
                b.segment(from, to, span, &interior, speeds)?;
            } else {
                b.classified_segment(from, to, span, &interior, class)?;
            }
        }
        let restrictions = read_restrictions(&mut r, rules, version == 1)?;
        ensure!(
            r.read(&mut [0])? == 0 && stream.stream.limit() == 0,
            "unexpected graph payload length"
        );
        ensure!(
            number(stream.stream.get_mut())? == stream.hash.finalize(),
            "graph checksum mismatch"
        );
        let mut graph = b.build()?;
        graph.set_restrictions(restrictions)?;
        Ok(graph)
    }
}

pub(super) fn read_restrictions(
    r: &mut impl Read,
    rules: u32,
    legacy: bool,
) -> Result<Vec<Restriction>> {
    let mut restrictions = Vec::new();
    for _ in 0..rules {
        let relation = i64::from_le_bytes(bytes(r)?);
        let [modes, only] = bytes(r)?;
        ensure!(only <= 1, "invalid restriction type");
        let condition = if legacy {
            None
        } else {
            match bytes::<1>(r)?[0] {
                0 => None,
                1 => Some(record(r)?),
                _ => anyhow::bail!("invalid conditional turn flag"),
            }
        };
        let mut arcs = Vec::new();
        for _ in 0..number(r)? {
            arcs.push(ArcId(number(r)?));
        }
        restrictions.push(Restriction {
            relation,
            condition,
            modes,
            only: only != 0,
            arcs,
        });
    }
    Ok(restrictions)
}

pub(super) fn write_restrictions(
    w: &mut impl Write,
    rules: &[Restriction],
    legacy: bool,
) -> Result<()> {
    for rule in rules {
        w.write_all(&rule.relation.to_le_bytes())?;
        w.write_all(&[rule.modes, u8::from(rule.only)])?;
        if !legacy {
            w.write_all(&[u8::from(rule.condition.is_some())])?;
            if let Some(condition) = &rule.condition {
                write_record(w, condition)?;
            }
        }
        w.write_all(&u32::try_from(rule.arcs.len())?.to_le_bytes())?;
        for arc in &rule.arcs {
            w.write_all(&arc.0.to_le_bytes())?;
        }
    }
    Ok(())
}

#[cfg(test)]
impl Graph {
    /// The writer of old formats, to test their readers.
    pub(crate) fn save_old(&self, path: &Path) -> Result<()> {
        let mut stream = Checked {
            stream: File::create(path)?,
            hash: crc32fast::Hasher::new(),
        };
        let mut w = io::BufWriter::new(&mut stream);
        w.write_all(MAGIC)?;
        let version = self.data.format.unwrap_or(VERSION);
        w.write_all(&version.to_le_bytes())?;
        w.write_all(&self.data.source_sha256)?;
        let d = self.diagnostics();
        for n in [
            d.missing_refs,
            d.conditional_objects,
            d.unresolved_restrictions,
            d.unsupported_restrictions,
        ] {
            w.write_all(&n.to_le_bytes())?;
        }
        for n in [
            self.vertices().len(),
            self.segments().len(),
            self.rules.len(),
        ] {
            w.write_all(&u32::try_from(n)?.to_le_bytes())?;
        }
        if !self.legacy() {
            w.write_all(&u32::try_from(self.data.classes.len())?.to_le_bytes())?;
            for facts in self.data.classes.iter() {
                write_record(&mut w, &facts)?;
            }
            w.write_all(&u32::try_from(self.data.nodes.len())?.to_le_bytes())?;
            for (id, &set) in &self.data.nodes {
                w.write_all(&id.to_le_bytes())?;
                write_record(&mut w, &self.data.barriers.get(set))?;
            }
        }
        for v in self.vertices() {
            w.write_all(&v.node.to_le_bytes())?;
            write_coord(&mut w, v.coord)?;
            w.write_all(&[v.pass])?;
        }
        for (i, s) in self.segments().iter().enumerate() {
            w.write_all(&s.span.way.to_le_bytes())?;
            for n in [s.span.first, s.span.last, s.from.0, s.to.0] {
                w.write_all(&n.to_le_bytes())?;
            }
            if !self.legacy() {
                w.write_all(&s.class.to_le_bytes())?;
            }
            if s.class == 0 {
                w.write_all(s.speeds.as_flattened())?;
            }
            let shape = self.shape(crate::SegmentId(i as u32));
            for &p in &shape[1..shape.len() - 1] {
                write_coord(&mut w, p)?;
            }
        }
        write_restrictions(&mut w, &self.rules, self.legacy())?;
        w.flush()?;
        drop(w);
        stream
            .stream
            .write_all(&stream.hash.finalize().to_le_bytes())?;
        Ok(())
    }
}
