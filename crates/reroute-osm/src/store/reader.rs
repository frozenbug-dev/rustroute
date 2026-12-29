//! An open file pins its immutable run across manifest replacement and collection.
//! Independent buffered cursors share the handle but never the seek position.
use super::{
    Changes, File, Index, Kind, Path, Result, Revision, Rows, Store, decode, digest, ensure, io,
    lock, merged, run_path,
};
use crate::Keys;
use anyhow::Context;
use sha2::{Digest, Sha256};
use std::io::{Read, Seek, SeekFrom, Write};
use std::sync::{Arc, Mutex};

pub trait Overlay: std::fmt::Debug + Sync {
    /// Latest record per typed ID, in kind and numeric ID order, including deletions.
    fn records(&self) -> Result<Rows<'_>>;

    /// Remove shadowed IDs before consulting the immutable source.
    fn select(
        &self,
        keys: &mut Keys,
        visit: &mut dyn FnMut(crate::Key, crate::Object) -> Result<()>,
    ) -> Result<()> {
        let Some(&last) = keys.last() else {
            return Ok(());
        };
        for row in self.records()? {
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

#[derive(Debug, Default)]
pub struct Reader {
    files: Vec<(Arc<Mutex<File>>, bool)>,
}

impl Reader {
    fn pin(dir: &Path, revision: &Revision) -> Result<Self> {
        let mut files = Vec::new();
        for run in &revision.runs {
            let mut f = File::open(run_path(dir, &run.checksum)?)?;
            ensure!(digest(&mut f)? == run.checksum, "damaged source run");
            files.push((Arc::new(Mutex::new(f)), run.records));
        }
        Ok(Self { files })
    }
    /// Read a compressed, ordered record stream saved by the tile updater.
    pub fn from_records(mut file: File) -> Result<Self> {
        file.rewind()?;
        // Older MBTiles held one compressed Changes JSON map.
        let mut first = [0];
        let _ = super::MultiGzDecoder::new(&mut file).read(&mut first)?;
        Ok(Self {
            files: vec![(Arc::new(Mutex::new(file)), first[0] != b'{')],
        })
    }
    pub fn save(overlay: &dyn Overlay, writer: impl Write) -> Result<()> {
        super::write_records(overlay.records()?, writer)
    }
    /// Keep only IDs that differ, including absent versus explicitly deleted.
    pub fn differences(&self, after: &dyn Overlay) -> Result<Keys> {
        let mut old = self.records()?;
        let mut new = after.records()?;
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
    /// Reproduce the canonical Changes JSON hashed by graph publication.
    pub fn fingerprint(&self, base: &str) -> Result<[u8; 32]> {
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
                head = rows.next().transpose()?;
            }
        }
        ensure!(head.is_none(), "unordered source records");
        hash.update(b"}}");
        Ok(hash.finalize().into())
    }
}
impl Overlay for Reader {
    fn records(&self) -> Result<Rows<'_>> {
        let streams = self
            .files
            .iter()
            .map(|(file, records)| {
                decode(
                    Cursor {
                        file: file.clone(),
                        offset: 0,
                    },
                    *records,
                )
            })
            .collect::<Result<Vec<_>>>()?;
        merged(streams)
    }
}

impl Store {
    pub fn reader(dir: &Path, index: &Index, sequence: u64) -> Result<Reader> {
        let _lock = lock(dir, false)?;
        let store = Self::read(dir)?;
        ensure!(store.base == index.source(), "wrong source index");
        Reader::pin(dir, store.revision(sequence)?)
    }
    /// Pin both sides of an exact batch under the same manifest lock.
    pub fn readers(
        dir: &Path,
        base: &str,
        source: &str,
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
        Ok((
            Reader::pin(
                dir,
                store
                    .previous
                    .as_ref()
                    .context("missing previous source revision")?,
            )?,
            Reader::pin(dir, &store.current)?,
        ))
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
