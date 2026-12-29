//! Keep small directory rows separate so comparing revisions never walks the blob table.
use super::{Connection, Groups, MbTilesSink, OpenFlags, Update, params};
use anyhow::{Context, Result, ensure};
use reroute_osm::{Overlay, Page, Reader};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, io::Write, path::Path, sync::Mutex};

fn create(conn: &Connection) -> Result<()> {
    // A rowid table packs large payload tails more tightly than SQLite index pages.
    conn.execute_batch(
        "CREATE TABLE reroute_pages (hash TEXT PRIMARY KEY, meta BLOB NOT NULL) WITHOUT ROWID;
        CREATE TABLE reroute_payloads (hash TEXT PRIMARY KEY, data BLOB NOT NULL);
        CREATE TABLE reroute_directory (id INTEGER PRIMARY KEY, digest BLOB NOT NULL);",
    )?;
    Ok(())
}

fn directory(
    conn: &Connection,
    mut visit: impl FnMut(&str, &[u8]) -> Result<()>,
) -> Result<[u8; 32]> {
    let mut query = conn.prepare("SELECT hash,meta FROM reroute_pages ORDER BY hash")?;
    let mut rows = query.query([])?;
    let mut hash = Sha256::new();
    while let Some(row) = rows.next()? {
        let key = row.get_ref(0)?.as_str()?;
        let meta = row.get_ref(1)?.as_blob()?;
        hash.update(key);
        hash.update((meta.len() as u64).to_le_bytes());
        hash.update(meta);
        visit(key, meta)?;
    }
    Ok(hash.finalize().into())
}

fn publish(conn: &Connection, overlay: &dyn Overlay) -> Result<()> {
    let mut hashes = conn.prepare("SELECT hash FROM reroute_pages")?;
    let mut retained = hashes
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<BTreeSet<String>>>()?;
    let mut add = conn.prepare("INSERT INTO reroute_pages VALUES (?,?)")?;
    let mut put = conn.prepare("INSERT INTO reroute_payloads VALUES (?,?)")?;
    Reader::publish(overlay, &mut retained, |page, bytes| {
        add.execute(params![page.checksum(), serde_json::to_vec(page)?])?;
        put.execute(params![page.checksum(), bytes])?;
        Ok(())
    })?;
    for key in retained {
        conn.prepare_cached("DELETE FROM reroute_pages WHERE hash=?")?
            .execute([&key])?;
        conn.prepare_cached("DELETE FROM reroute_payloads WHERE hash=?")?
            .execute([&key])?;
    }
    let digest = directory(conn, |_, _| Ok(()))?;
    conn.execute(
        "INSERT OR REPLACE INTO reroute_directory VALUES (1,?)",
        [digest],
    )?;
    Ok(())
}

impl MbTilesSink {
    /// Initialize contributor and overlay indexes inside the tile transaction.
    pub fn start_sources(&self, overlay: &dyn Overlay) -> Result<()> {
        self.conn.execute_batch(
            "CREATE TABLE reroute_sources (tile INTEGER PRIMARY KEY, ids BLOB NOT NULL);",
        )?;
        create(&self.conn)?;
        publish(&self.conn, overlay)
    }
}

impl Update {
    fn legacy(&self) -> Result<bool> {
        Ok(self.conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='reroute_overlay')",[],|row|row.get(0))?)
    }

    /// The writer already holds BEGIN IMMEDIATE. Finish all reads of the old
    /// revision before editing tiles, since SQLite may spill dirty pages.
    pub fn overlay(&self, work: &Path) -> Result<Reader> {
        if self.legacy()? {
            let mut file = tempfile::tempfile_in(work)?;
            let mut query = self
                .conn
                .prepare("SELECT changes FROM reroute_overlay ORDER BY rowid")?;
            let mut rows = query.query([])?;
            while let Some(row) = rows.next()? {
                file.write_all(row.get_ref(0)?.as_blob()?)?;
            }
            return Reader::from_records(file);
        }
        let mut pages = Vec::new();
        let actual = directory(&self.conn, |key, bytes| {
            let page: Page = serde_json::from_slice(bytes)?;
            ensure!(page.checksum() == key, "overlay page key mismatch");
            pages.push(page);
            Ok(())
        })?;
        let expected: [u8; 32] = self.conn.query_row(
            "SELECT digest FROM reroute_directory WHERE id=1",
            [],
            |row| row.get(0),
        )?;
        ensure!(actual == expected, "damaged overlay directory");
        let read = Mutex::new(Connection::open_with_flags(
            self.conn.path().context("missing archive path")?,
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?);
        Reader::from_pages(pages, move |hash| {
            let conn = read
                .lock()
                .map_err(|_| anyhow::anyhow!("overlay reader poisoned"))?;
            Ok(conn
                .prepare_cached("SELECT data FROM reroute_payloads WHERE hash=?")?
                .query_row([hash], |row| row.get(0))?)
        })
    }

    pub fn commit_overlay(self, overlay: &dyn Overlay) -> Result<usize> {
        if self.legacy()? {
            create(&self.conn)?;
            self.conn.execute_batch("DROP TABLE reroute_overlay")?;
        }
        publish(&self.conn, overlay)?;
        self.finish(&Groups::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reroute_osm::Changes;

    #[test]
    fn retained_payloads_are_untouched_and_failed_publication_rolls_back() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("archive");
        let db = Connection::open(&path)?;
        db.execute_batch(
            "CREATE TABLE reroute_settings(settings TEXT);
            INSERT INTO reroute_settings VALUES ('test');
            CREATE TABLE reroute_groups(id INTEGER,hash BLOB);",
        )?;
        create(&db)?;
        let mut original = Changes::default();
        original.nodes.insert(1, None);
        publish(&db, &original)?;
        db.execute_batch(
            "CREATE TRIGGER forbid_delete BEFORE DELETE ON reroute_payloads
            BEGIN SELECT RAISE(ABORT,'unexpected removal'); END;
            CREATE TRIGGER forbid_update BEFORE UPDATE ON reroute_payloads
            BEGIN SELECT RAISE(ABORT,'unexpected rewrite'); END;",
        )?;
        let open = || Update::open(&path, "test", false, &mut Groups::new());
        let mut next = original.clone();
        next.ways.insert(2, None);
        open()?.commit_overlay(&next)?;
        let count = || {
            db.query_row("SELECT count(*) FROM reroute_payloads", [], |row| {
                row.get::<_, i64>(0)
            })
        };
        assert_eq!(count()?, 2);
        let mut rejected = original.clone();
        rejected.relations.insert(3, None);
        assert!(open()?.commit_overlay(&rejected).is_err());
        assert_eq!(count()?, 2);
        assert!(open()?.overlay(dir.path())?.differences(&next)?.is_empty());
        db.execute_batch(
            "DROP TRIGGER forbid_update; UPDATE reroute_payloads SET data=zeroblob(length(data));",
        )?;
        let reader = open()?.overlay(dir.path())?;
        assert!(reader.differences(&original).is_err());
        db.execute_batch("DELETE FROM reroute_pages;")?;
        assert!(open()?.overlay(dir.path()).is_err());
        Ok(())
    }
}
