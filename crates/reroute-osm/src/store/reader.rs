//! An open file pins its immutable run across manifest replacement and collection.
//! Independent buffered cursors share the handle but never the seek position.
mod archive;
mod lookup;
use super::{
    Changes, File, Index, Kind, Path, Result, Revision, Rows, Store, decode, digest, ensure, io,
    lock, merged, run_path,
};
use super::{
    Records,
    pages::{self, Page},
};
use crate::Keys;
use anyhow::Context;
use sha2::{Digest, Sha256};
use std::io::{Read, Seek, SeekFrom, Write};
use std::sync::{Arc, Mutex};

pub trait Overlay: std::fmt::Debug + Sync {
    /// Latest record per typed ID, in kind and numeric ID order, including deletions.
    fn records(&self) -> Result<Rows<'_>>;

    /// An indexed source can reuse unchanged members during archive export.
    fn indexed(&self) -> Option<&Reader> {
        None
    }

    /// A superset of the requested records, ordered by typed ID.
    fn candidates(&self, _keys: &Keys) -> Result<Rows<'_>> {
        self.records()
    }

    /// Apply replacements in publication order, including parents that lost a reference.
    fn update_parents(&self, keys: &Keys, result: &mut Keys) -> Result<()> {
        apply_parents(self.records()?, keys, result)
    }

    /// Remove shadowed IDs before consulting the immutable source.
    fn select(
        &self,
        keys: &mut Keys,
        visit: &mut dyn FnMut(crate::Key, crate::Object) -> Result<()>,
    ) -> Result<()> {
        select(self.candidates(keys)?, keys, visit)
    }
}

fn select(
    rows: Rows<'_>,
    keys: &mut Keys,
    visit: &mut dyn FnMut(crate::Key, crate::Object) -> Result<()>,
) -> Result<()> {
    let Some(&last) = keys.last() else {
        return Ok(());
    };
    for row in rows {
        let (key, object) = row?;
        if key > last {
            break;
        }
        if keys.remove(&key)
            && let Some(o) = object
        {
            visit(key, o)?;
        }
        if keys.is_empty() {
            break;
        }
    }
    Ok(())
}

fn apply_parents(rows: Rows<'_>, keys: &Keys, result: &mut Keys) -> Result<()> {
    for row in rows {
        let (key, o) = row?;
        if o.is_some_and(|o| o.children().any(|c| keys.contains(&c))) {
            result.insert(key);
        } else {
            result.remove(&key);
        }
    }
    Ok(())
}

impl Overlay for Changes {
    fn select(
        &self,
        keys: &mut Keys,
        visit: &mut dyn FnMut(crate::Key, crate::Object) -> Result<()>,
    ) -> Result<()> {
        for &key in keys.iter() {
            if let Some(Some(o)) = self.get(key) {
                visit(key, o.clone())?;
            }
        }
        keys.retain(|&key| self.get(key).is_none());
        Ok(())
    }
    fn records(&self) -> Result<Rows<'_>> {
        Ok(Box::new(self.entries().map(|(k, o)| Ok((k, o.cloned())))))
    }
}

#[derive(Debug)]
struct Cursor {
    file: Arc<Mutex<File>>,
    offset: u64,
}
impl Read for Cursor {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut f = self
            .file
            .lock()
            .map_err(|_| io::Error::other("source cursor poisoned"))?;
        f.seek(SeekFrom::Start(self.offset))?;
        let n = f.read(buf)?;
        self.offset += n as u64;
        Ok(n)
    }
}

type Fetch = dyn Fn(&str) -> Result<Vec<u8>> + Send + Sync;
#[derive(Clone)]
enum Source {
    File(Arc<Mutex<File>>),
    Archive(Arc<Fetch>),
}
impl std::fmt::Debug for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::File(_) => "File",
            Self::Archive(_) => "Archive",
        })
    }
}
impl Source {
    fn load(&self, page: &Page) -> Result<Vec<u8>> {
        let bytes = match self {
            Self::Archive(fetch) => fetch(&page.hash)?,
            Self::File(file) => {
                let mut bytes = vec![0; usize::try_from(page.bytes)?];
                Cursor {
                    file: file.clone(),
                    offset: page.offset,
                }
                .read_exact(&mut bytes)?;
                bytes
            }
        };
        ensure!(
            bytes.len() as u64 == page.bytes
                && (page.hash.is_empty() || format!("{:x}", Sha256::digest(&bytes)) == page.hash),
            "damaged change page"
        );
        Ok(bytes)
    }
}

#[derive(Debug)]
struct RunFile {
    source: Source,
    records: bool,
    pages: Arc<[Page]>,
}
impl RunFile {
    fn new(mut file: File, records: bool) -> Result<Self> {
        let pages = if records {
            pages::directory(&mut file)?
        } else {
            Vec::new()
        };
        Ok(Self {
            source: Source::File(Arc::new(Mutex::new(file))),
            records,
            pages: pages.into(),
        })
    }
    fn pin(dir: &Path, run: &super::Run) -> Result<Self> {
        let mut file = File::open(run_path(dir, &run.checksum)?)?;
        let Some(sum) = &run.directory else {
            ensure!(digest(&mut file)? == run.checksum, "damaged source run");
            return Self::new(file, run.records);
        };
        let mut index = File::open(super::directory_path(dir, sum)?)?;
        ensure!(digest(&mut index)? == *sum, "damaged source directory");
        let (checksum, mut pages): (String, Vec<Page>) =
            serde_json::from_reader(super::BufReader::new(super::MultiGzDecoder::new(index)))?;
        ensure!(
            checksum == run.checksum
                && !pages.is_empty()
                && pages::validate(&mut pages)? == file.metadata()?.len(),
            "source directory mismatch"
        );
        Ok(Self {
            source: Source::File(Arc::new(Mutex::new(file))),
            records: true,
            pages: pages.into(),
        })
    }
    fn scan(&self, keep: impl Fn(&Page) -> bool) -> Result<Records> {
        if self.pages.is_empty() {
            let Source::File(file) = &self.source else {
                return Ok(Box::new(std::iter::empty()));
            };
            return decode(
                Cursor {
                    file: file.clone(),
                    offset: 0,
                },
                self.records,
            );
        }
        let indices = self
            .pages
            .iter()
            .enumerate()
            .filter(|(_, p)| keep(p))
            .map(|(i, _)| i)
            .collect::<Vec<_>>();
        Ok(self.rows(indices))
    }
    fn rows(&self, indices: Vec<usize>) -> Records {
        let pages = self.pages.clone();
        let source = self.source.clone();
        Box::new(indices.into_iter().flat_map(move |i| {
            match source
                .load(&pages[i])
                .and_then(|b| decode(io::Cursor::new(b), true))
            {
                Ok(rows) => rows,
                Err(e) => Box::new(std::iter::once(Err(e))) as Records,
            }
        }))
    }
}

pub(super) fn open(run: &super::Run, dir: &Path) -> Result<Records> {
    RunFile::pin(dir, run)?.scan(|_| true)
}

#[derive(Debug, Default)]
pub struct Reader {
    lookup: Mutex<lookup::Cache>,
    files: Vec<RunFile>,
    identity: Option<[u8; 32]>,
    cached: std::sync::OnceLock<(String, [u8; 32])>,
}

impl Reader {
    fn pin(dir: &Path, revision: &Revision) -> Result<Self> {
        let mut files = Vec::new();
        for run in &revision.runs {
            files.push(RunFile::pin(dir, run)?);
        }
        let mut hash = Sha256::new();
        for run in &revision.runs {
            hash.update(run.checksum.as_bytes());
            hash.update([u8::from(run.records)]);
        }
        Ok(Self {
            files,
            identity: Some(hash.finalize().into()),
            ..Self::default()
        })
    }
    /// Read a compressed, ordered record stream saved by the tile updater.
    pub fn from_records(mut file: File) -> Result<Self> {
        file.rewind()?;
        // Older MBTiles held one compressed Changes JSON map.
        let mut first = [0];
        let _ = super::MultiGzDecoder::new(&mut file).read(&mut first)?;
        Ok(Self {
            files: vec![RunFile::new(file, first[0] != b'{')?],
            ..Self::default()
        })
    }
    pub fn from_pages(
        mut pages: Vec<Page>,
        fetch: impl Fn(&str) -> Result<Vec<u8>> + Send + Sync + 'static,
    ) -> Result<Self> {
        pages.sort_unstable_by_key(|p| p.first);
        pages::validate(&mut pages)?;
        Ok(Self {
            files: vec![RunFile {
                source: Source::Archive(Arc::new(fetch)),
                pages: pages.into(),
                records: true,
            }],
            ..Self::default()
        })
    }
    pub fn save(overlay: &dyn Overlay, mut writer: impl Write) -> Result<()> {
        let mut empty = true;
        Self::publish(
            overlay,
            &mut std::collections::BTreeSet::new(),
            |_, bytes| {
                empty = false;
                writer.write_all(bytes)?;
                Ok(())
            },
        )?;
        if empty {
            super::GzEncoder::new(writer, super::Compression::fast()).finish()?;
        }
        Ok(())
    }
    /// Keep only IDs that differ, including absent versus explicitly deleted.
    pub fn differences(&self, after: &dyn Overlay) -> Result<Keys> {
        let (mut old, mut new) = if let Some(other) = after.indexed() {
            let skip = self.common(other)?;
            (
                self.filtered(|p| !skip.contains(&p.first))?,
                other.filtered(|p| !skip.contains(&p.first))?,
            )
        } else {
            (self.records()?, after.records()?)
        };
        let mut a = old.next().transpose()?;
        let mut b = new.next().transpose()?;
        let mut edits = Keys::new();
        while let Some(key) = a.iter().chain(&b).map(|row| row.0).min() {
            if a != b {
                edits.insert(key);
            }
            if a.as_ref().is_some_and(|r| r.0 == key) {
                a = old.next().transpose()?;
            }
            if b.as_ref().is_some_and(|r| r.0 == key) {
                b = new.next().transpose()?;
            }
        }
        Ok(edits)
    }
    /// Bind an already computed graph fingerprint to this exact ordered set of immutable runs.
    pub fn proof(&self, base: &str, graph: &str) -> Option<String> {
        let mut h = Sha256::new();
        h.update(self.identity?);
        h.update(base);
        h.update(graph);
        Some(format!("{:x}", h.finalize()))
    }
    /// A compacted or replaced run invalidates the shortcut and falls back to canonical hashing.
    pub fn reuse(&self, base: &str, graph: &str, proof: &str) -> Result<()> {
        if self.proof(base, graph).as_deref() == Some(proof) {
            ensure!(
                graph.len() == 64 && graph.is_ascii(),
                "invalid source fingerprint"
            );
            let mut hash = [0; 32];
            for (i, b) in hash.iter_mut().enumerate() {
                *b = u8::from_str_radix(&graph[2 * i..2 * i + 2], 16)?;
            }
            let _ = self.cached.set((base.to_owned(), hash));
        }
        Ok(())
    }
    /// Reproduce the canonical Changes JSON hashed by graph publication.
    pub fn fingerprint(&self, base: &str) -> Result<[u8; 32]> {
        if let Some((source, hash)) = self.cached.get()
            && source == base
        {
            return Ok(*hash);
        }
        self.fingerprint_with(base, |_| {})
    }

    /// Collect global routing rules during the canonical fingerprint pass.
    pub fn fingerprint_with(
        &self,
        base: &str,
        mut visit: impl FnMut(super::Record),
    ) -> Result<[u8; 32]> {
        let mut hash = Sha256::new();
        hash.update(base);
        let mut rows = self.records()?;
        let mut head = rows.next().transpose()?;
        for (kind, prefix) in [
            (Kind::Node, "{\"nodes\":{"),
            (Kind::Way, "},\"ways\":{"),
            (Kind::Relation, "},\"relations\":{"),
        ] {
            hash.update(prefix);
            let mut comma = false;
            while head.as_ref().is_some_and(|r| r.0.0 == kind) {
                let ((_, id), o) = head.take().context("missing record")?;
                if comma {
                    hash.update(b",");
                }
                comma = true;
                write!(hash, "\"{id}\":")?;
                serde_json::to_writer(&mut hash, &o)?;
                visit(((kind, id), o));
                head = rows.next().transpose()?;
            }
        }
        ensure!(head.is_none(), "unordered source records");
        hash.update(b"}}");
        let result = hash.finalize().into();
        let _ = self.cached.set((base.to_owned(), result));
        Ok(result)
    }
}
impl Reader {
    fn filtered(&self, keep: impl Fn(&Page) -> bool) -> Result<Records> {
        merged(
            self.files
                .iter()
                .map(|f| f.scan(&keep))
                .collect::<Result<_>>()?,
        )
    }
}
impl Overlay for Reader {
    fn indexed(&self) -> Option<&Reader> {
        Some(self)
    }
    fn records(&self) -> Result<Rows<'_>> {
        self.filtered(|_| true)
    }
    fn candidates(&self, keys: &Keys) -> Result<Rows<'_>> {
        self.filtered(|p| p.matches(keys))
    }
    fn select(
        &self,
        keys: &mut Keys,
        visit: &mut dyn FnMut(crate::Key, crate::Object) -> Result<()>,
    ) -> Result<()> {
        self.select_rows(keys, visit)
    }
    fn update_parents(&self, keys: &Keys, result: &mut Keys) -> Result<()> {
        self.parents(keys, result)
    }
}

impl Store {
    pub fn reader(dir: &Path, index: &Index, sequence: u64) -> Result<Reader> {
        let _lock = lock(dir, false)?;
        let store = Self::read(dir)?;
        ensure!(store.base == index.source(), "wrong source index");
        Reader::pin(dir, store.revision(sequence)?)
    }
    /// Pin both sides of a single replication step under the same manifest lock.
    pub fn readers(
        dir: &Path,
        base: &str,
        source: &str,
        sequence: u64,
        checksum: &str,
    ) -> Result<(Reader, Reader)> {
        let previous = sequence
            .checked_sub(1)
            .context("missing previous source revision")?;
        Self::batch_readers(dir, base, source, previous, sequence, checksum)
    }

    /// Pin both endpoints of an exact batch, including a multi-file publication.
    pub fn batch_readers(
        dir: &Path,
        base: &str,
        source: &str,
        previous: u64,
        sequence: u64,
        checksum: &str,
    ) -> Result<(Reader, Reader)> {
        let _lock = lock(dir, false)?;
        let store = Self::read(dir)?;
        ensure!(
            store.base == base && store.source == source,
            "source identity mismatch"
        );
        ensure!(
            store.current.sequence == sequence && store.current.digest.as_deref() == Some(checksum),
            "apply this exact batch to the source store first"
        );
        let before = store
            .previous
            .as_ref()
            .context("missing previous source revision")?;
        ensure!(
            before.sequence == previous,
            "wrong previous source sequence"
        );
        Ok((Reader::pin(dir, before)?, Reader::pin(dir, &store.current)?))
    }
    pub fn edit_readers(
        dir: &Path,
        index: &Index,
        path: &Path,
    ) -> Result<(Reader, Reader, Changes)> {
        let store = Self::status(dir)?;
        let mut file = File::open(path)?;
        let (before, after) = Self::readers(
            dir,
            index.source(),
            &store.source,
            store.current.sequence,
            &digest(&mut file)?,
        )?;
        Ok((before, after, Changes::from_file(file)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Kind::{Node, Relation, Way},
        Object,
    };

    fn archived(changes: &dyn Overlay) -> Reader {
        let mut file = tempfile::tempfile().unwrap();
        Reader::save(changes, &mut file).unwrap();
        Reader::from_records(file).unwrap()
    }

    #[test]
    fn cached_queries_share_validated_pages_and_honor_newer_replacements() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let loads = Arc::new(AtomicUsize::new(0));
        let mut reader = Reader::default();
        for refs in [[Some(7), Some(7)], [None, Some(9)]] {
            let mut changes = Changes::default();
            for (id, child) in [1, 2].into_iter().zip(refs) {
                changes.ways.insert(
                    id,
                    child.map(|node| Object {
                        refs: vec![node, node],
                        ..Object::default()
                    }),
                );
            }
            let mut members = vec![];
            let mut payloads = std::collections::BTreeMap::new();
            pages::encode(changes.records().unwrap(), |meta, bytes| {
                payloads.insert(meta.hash.clone(), bytes.to_vec());
                members.push(meta);
                Ok(())
            })
            .unwrap();
            let reads = loads.clone();
            let run = Reader::from_pages(members, move |hash| {
                reads.fetch_add(1, Ordering::Relaxed);
                Ok(payloads[hash].clone())
            })
            .unwrap();
            reader.files.extend(run.files);
        }
        for _ in 0..3 {
            let mut parents = Keys::from([(Way, 1), (Way, 3)]);
            reader
                .update_parents(&Keys::from([(Node, 7)]), &mut parents)
                .unwrap();
            assert_eq!(parents, Keys::from([(Way, 3)]));
            reader
                .update_parents(&Keys::from([(Node, 9)]), &mut parents)
                .unwrap();
            assert_eq!(parents, Keys::from([(Way, 2), (Way, 3)]));
            let mut keys = Keys::from([(Way, 1), (Way, 2), (Way, 3)]);
            let mut found = Vec::new();
            reader
                .select(&mut keys, &mut |key, o| {
                    found.push((key, o.refs));
                    Ok(())
                })
                .unwrap();
            assert_eq!(keys, Keys::from([(Way, 3)]));
            assert_eq!(found, vec![((Way, 2), vec![9, 9])]);
        }
        assert_eq!(loads.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn mixed_unindexed_and_indexed_runs_keep_the_latest_value() {
        let mut initial = Changes::default();
        initial.nodes.insert(1, Some(Object::default()));
        initial.ways.insert(
            5,
            Some(Object {
                refs: vec![1],
                ..Object::default()
            }),
        );
        let mut file = tempfile::tempfile().unwrap();
        let mut gzip = flate2::write::GzEncoder::new(&mut file, flate2::Compression::fast());
        for record in initial.records().unwrap() {
            serde_json::to_writer(&mut gzip, &record.unwrap()).unwrap();
            gzip.write_all(b"\n").unwrap();
        }
        gzip.finish().unwrap();
        let mut mixed = Reader::from_records(file).unwrap();
        assert!(mixed.files[0].pages.is_empty());
        let mut next = Changes::default();
        next.ways.insert(5, None);
        mixed.files.extend(archived(&next).files);
        let mut parents = Keys::new();
        mixed
            .update_parents(&Keys::from([(Node, 1)]), &mut parents)
            .unwrap();
        assert!(parents.is_empty());
        initial.merge(next);
        let saved = archived(&mixed);
        assert_eq!(saved.files[0].pages.len(), 2);
        assert!(saved.differences(&initial).unwrap().is_empty());
    }

    #[test]
    fn point_reads_skip_unrelated_members_and_check_header_integrity() {
        let mut changes = Changes::default();
        changes.nodes.extend((0..6000).map(|id| (id, None)));
        changes.ways.insert(0, None);
        let reader = archived(&changes);
        let pages = &reader.files[0].pages;
        assert_eq!(pages.len(), 4);
        let keys = Keys::from([(Node, 0), (Node, 5999)]);
        let rows = reader
            .candidates(&keys)
            .unwrap()
            .collect::<Result<Vec<_>>>()
            .unwrap();
        assert_eq!(rows.len(), 2048 + 6000 - 4096);
        assert!(
            rows.iter()
                .all(|((kind, id), _)| *kind == Node && !(2048..4096).contains(id))
        );
        let mut file = tempfile::tempfile().unwrap();
        Reader::save(&changes, &mut file).unwrap();
        file.seek(SeekFrom::Start(pages[1].offset + 16)).unwrap();
        file.write_all(&[0; 4]).unwrap();
        assert!(Reader::from_records(file).is_err());
    }

    #[test]
    fn overlapping_runs_resolve_deletions_and_lost_references_before_export() {
        let mut changes = Changes::default();
        changes.nodes.extend((0..6000).map(|id| (id, None)));
        for id in [1, 2, 3] {
            changes.ways.insert(
                id,
                Some(Object {
                    refs: vec![7],
                    ..Object::default()
                }),
            );
        }
        changes.relations.insert(3, None);
        let prior = archived(&changes);
        let mut current = archived(&changes);
        let mut batch = Changes::default();
        batch.nodes.insert(2000, Some(Object::default()));
        batch.nodes.insert(4100, Some(Object::default()));
        batch.ways.insert(1, None);
        batch.ways.insert(
            2,
            Some(Object {
                refs: vec![8],
                ..Object::default()
            }),
        );
        current.files.extend(archived(&batch).files);
        let mut parents = Keys::from([(Way, 1), (Relation, 3)]);
        current
            .update_parents(&Keys::from([(Node, 7)]), &mut parents)
            .unwrap();
        assert_eq!(parents, Keys::from([(Way, 3)]));
        let expected = Keys::from([(Way, 1), (Way, 2), (Node, 2000), (Node, 4100)]);
        assert_eq!(prior.differences(&current).unwrap(), expected);
        changes.merge(batch);
        let exported = archived(&current);
        assert_eq!(
            exported.fingerprint("base").unwrap(),
            changes.fingerprint("base").unwrap()
        );
        assert_eq!(exported.differences(&prior).unwrap(), expected);
        assert!(exported.differences(&current).unwrap().is_empty());
    }
}
