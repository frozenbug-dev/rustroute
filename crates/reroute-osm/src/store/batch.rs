//! Sort OSC events externally by ID partition, typed key, then input order.
//! Partitioning by the high ID bits bounds how much cold history a carry rewrites.
use super::{
    BTreeMap, BudgetWriter, Changes, Compression, File, GzEncoder, MultiGzDecoder, Path, Record,
    Result, Rows, Run, stage,
};
use anyhow::Context;
use std::io::{BufReader, BufWriter, Seek, Write};

/// Keep batches of serialized records bounded even for long relation member lists.
const BUDGET: usize = 32 << 20;
/// IDs per independent binary counter.
const WIDTH: i64 = 1 << 28;
type Event = (Record, Option<i32>);
type Events = Box<dyn Iterator<Item = Result<Event>>>;
fn order(((key, _), _): &Event) -> (i64, crate::Key) {
    (key.1 / WIDTH, *key)
}

fn merge(mut streams: Vec<Events>) -> Result<Events> {
    let mut heads = streams
        .iter_mut()
        .map(|s| s.next().transpose())
        .collect::<Result<Vec<_>>>()?;
    Ok(Box::new(std::iter::from_fn(move || {
        let i = heads
            .iter()
            .enumerate()
            .filter_map(|(i, h)| h.as_ref().map(|row| (order(row), i)))
            .min()?
            .1;
        let row = heads[i].take()?;
        match streams[i].next().transpose() {
            Ok(next) => {
                heads[i] = next;
                Some(Ok(row))
            }
            Err(e) => Some(Err(e)),
        }
    })))
}

fn spill(dir: &Path, rows: Events, left: &mut u64) -> Result<(Events, u64)> {
    let mut tmp = stage(dir)?;
    let mut out = BufWriter::new(GzEncoder::new(
        BudgetWriter {
            file: tmp.as_file_mut(),
            remaining: *left,
        },
        Compression::fast(),
    ));
    for event in rows {
        serde_json::to_writer(&mut out, &event?)?;
        out.write_all(b"\n")?;
    }
    out.into_inner()
        .map_err(std::io::IntoInnerError::into_error)?
        .finish()?;
    let size = tmp.as_file().metadata()?.len();
    *left -= size;
    tmp.as_file_mut().rewind()?;
    let input = BufReader::new(MultiGzDecoder::new(BufReader::new(tmp)));
    let iter = serde_json::Deserializer::from_reader(input)
        .into_iter::<Event>()
        .map(|r| r.map_err(Into::into));
    Ok((Box::new(iter), size))
}

fn sorted(dir: &Path, files: Vec<File>, left: &mut u64, limit: usize) -> Result<Events> {
    let mut chunks = Vec::new();
    let mut buffer = Vec::new();
    let mut size = 0;
    // Keep a single ordered sort across the whole window. Stable ties put the
    // last object version last, even if an earlier minute spilled to disk.
    Changes::stream_files(files, |record, version| {
        size += size_of::<Event>()
            + record.1.as_ref().map_or(0, |o| {
                o.refs.capacity() * 8
                    + o.tags
                        .iter()
                        .map(|(k, v)| k.len() + v.len() + 96)
                        .sum::<usize>()
                    + o.members
                        .iter()
                        .map(|(a, b, _)| a.len() + b.len() + 96)
                        .sum::<usize>()
            });
        buffer.push((record, version));
        if size >= limit {
            buffer.sort_by_key(order);
            let rows: Events = Box::new(std::mem::take(&mut buffer).into_iter().map(Ok));
            let (mut rows, mut n) = spill(dir, rows, left)?;
            let mut level = 0;
            while chunks.last().is_some_and(|(l, _, _)| *l == level) {
                let (_, prior, bytes) = chunks.pop().context("missing batch run")?;
                let (next, used) = spill(dir, merge(vec![prior, rows])?, left)?;
                *left += bytes + n;
                n = used;
                rows = next;
                level += 1;
            }
            chunks.push((level, rows, n));
            size = 0;
        }
        Ok(())
    })?;
    buffer.sort_by_key(order);
    let mut streams = chunks
        .into_iter()
        .map(|(_, rows, _)| rows)
        .collect::<Vec<_>>();
    streams.push(Box::new(buffer.into_iter().map(Ok)));
    merge(streams)
}

fn latest(rows: Events) -> super::Records {
    let mut events = rows.peekable();
    Box::new(std::iter::from_fn(move || {
        let (mut current, _) = match events.next()? {
            Ok(row) => row,
            Err(e) => return Some(Err(e)),
        };
        while let Some(Ok((record, version))) =
            events.next_if(|e| e.as_ref().is_ok_and(|(r, _)| r.0 == current.0))
        {
            if let (Some(next), Some(last)) = (version, &current.1)
                && last.version.is_some_and(|v| v >= next)
            {
                return Some(Err(anyhow::anyhow!("stale object version")));
            }
            current = record;
        }
        Some(Ok(current))
    }))
}

fn groups(runs: &[Run]) -> BTreeMap<Option<i64>, Vec<Run>> {
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    for run in runs {
        groups.entry(run.bucket).or_default().push(run.clone());
    }
    groups
}
fn size(dir: &Path, run: &Run) -> Result<u64> {
    let mut bytes = super::run_path(dir, &run.checksum)?.metadata()?.len();
    if let Some(sum) = &run.directory {
        bytes += super::directory_path(dir, sum)?.metadata()?.len();
    }
    Ok(bytes)
}

pub(super) fn apply(dir: &Path, files: Vec<File>, runs: &[Run], mut left: u64) -> Result<Vec<Run>> {
    let mut events = latest(sorted(dir, files, &mut left, BUDGET)?).peekable();
    let mut partitions = groups(runs);
    while let Some(first) = events.next() {
        let first = first?;
        let ((_, id), _) = first;
        let bucket = Some(id / WIDTH);
        let runs = partitions.entry(bucket).or_default();
        let mut inputs = Vec::<Rows<'_>>::new();
        let mut level = 0;
        while runs.last().is_some_and(|r| r.level == level) {
            inputs.push(runs.pop().context("missing source run")?.open(dir)?);
            level += 1;
        }
        inputs.reverse();
        inputs.push(Box::new(std::iter::once(Ok(first)).chain(
            std::iter::from_fn(|| {
                events.next_if(|e| {
                    e.as_ref()
                        .map_or(true, |((_, id), _)| Some(*id / WIDTH) == bucket)
                })
            }),
        )));
        let mut run = Run::write(dir, inputs, level, left)?;
        run.bucket = bucket;
        left = left.saturating_sub(size(dir, &run)?);
        runs.push(run);
    }
    Ok(partitions.into_values().flatten().collect())
}

pub(super) fn compact(
    dir: &Path,
    runs: &[Run],
    mut left: u64,
    target: Option<i64>,
) -> Result<Vec<Run>> {
    anyhow::ensure!(
        target.is_none() || runs.iter().any(|r| r.bucket == target),
        "unknown source partition"
    );
    let mut output = Vec::new();
    for (bucket, mut parts) in groups(runs) {
        if target.is_some() && target != bucket {
            output.extend(parts);
            continue;
        }
        let first = &parts[0];
        if first.indexed && parts.len() == 1 {
            if first.directory.is_some() {
                first.open(dir)?.try_for_each(|row| row.map(drop))?;
            } else {
                let before = size(dir, first)?;
                parts[0].attach_directory(dir, left)?;
                left = left.saturating_sub(size(dir, &parts[0])? - before);
            }
            if target.is_some() {
                parts[0].level = u32::MAX;
            }
            output.extend(parts);
        } else {
            let inputs = parts.iter().map(|r| r.open(dir)).collect::<Result<_>>()?;
            let mut run = Run::write(
                dir,
                inputs,
                if target.is_some() {
                    u32::MAX
                } else {
                    first.level
                },
                left,
            )?;
            run.bucket = bucket;
            left = left.saturating_sub(size(dir, &run)?);
            output.push(run);
        }
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write as _;
    #[test]
    fn local_carry_preserves_cold_partition() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("batch.osc");
        let write = |body: &str, runs: &[Run]| -> Result<Vec<Run>> {
            std::fs::write(
                &path,
                format!(r#"<osmChange version="0.6"><delete>{body}</delete></osmChange>"#),
            )?;
            apply(dir.path(), vec![File::open(&path)?], runs, u64::MAX)
        };
        let first = write(r#"<way id="1"/><node id="400000000"/>"#, &[])?;
        assert_eq!(first.len(), 2);
        let second = write(r#"<way id="2"/>"#, &first)?;
        assert_eq!(second.len(), 2);
        assert_eq!(second[0].level, 1);
        assert_eq!(second[1].checksum, first[1].checksum);
        assert_eq!(second[1].directory, first[1].directory);
        let frozen = compact(dir.path(), &second, u64::MAX, Some(0))?;
        let later = write(r#"<way id="3"/>"#, &frozen)?;
        let carried = write(r#"<way id="4"/>"#, &later)?;
        assert_eq!(carried.len(), 3);
        assert_eq!(carried[0].checksum, second[0].checksum);
        assert_eq!(carried[2].checksum, second[1].checksum);
        let rows = super::super::merged(
            second
                .iter()
                .map(|r| r.open(dir.path()))
                .collect::<Result<_>>()?,
        )?
        .collect::<Result<Vec<_>>>()?;
        assert_eq!(rows.len(), 3);
        assert!(rows.windows(2).all(|pair| pair[0].0 < pair[1].0));
        Ok(())
    }

    #[test]
    fn spills_preserve_event_order_and_validate_versions() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("batch.osc");
        let mut body = String::new();
        for v in 1..=16 {
            write!(body, r#"<node id="3" lat="{v}" lon="1" version="{v}"/>"#)?;
        }
        std::fs::write(
            &path,
            format!(r#"<osmChange version="0.6"><modify>{body}</modify></osmChange>"#),
        )?;
        let last = dir.path().join("last.osc");
        for end in [17, 15] {
            std::fs::write(
                &last,
                format!(
                    r#"<osmChange version="0.6"><modify><node id="3" lat="7" lon="2" version="{end}"/></modify></osmChange>"#
                ),
            )?;
            let mut left = 1024 * 1024;
            let files = vec![File::open(&path)?, File::open(&last)?];
            let rows = latest(sorted(dir.path(), files, &mut left, 1)?).collect::<Result<Vec<_>>>();
            if end == 15 {
                assert!(rows.is_err());
            } else {
                let data = rows?;
                assert_eq!(data.len(), 1);
                assert_eq!(data[0].1.as_ref().unwrap().version, Some(17));
            }
        }
        Ok(())
    }
}
