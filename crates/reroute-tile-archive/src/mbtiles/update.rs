//! Transactional edits to archives initialized with a rendered-feature index.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use anyhow::{Context, Result, ensure};
use reroute_tile_core::TileCoord;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};

use twox_hash::XxHash3_128;

mod overlay;
use super::{DEDUP_MAX, MbTilesSink, stored_bytes, tms_row};

/// Group number to fingerprint. A missing fingerprint deletes a previously populated group.
pub type Groups = BTreeMap<u32, Option<u128>>;

fn write_groups(conn: &Connection, groups: &Groups) -> Result<()> {
    let mut put = conn.prepare("INSERT OR REPLACE INTO reroute_groups VALUES (?, ?)")?;
    let mut del = conn.prepare("DELETE FROM reroute_groups WHERE id = ?")?;
    for (&id, hash) in groups {
        if let Some(hash) = hash {
            put.execute(params![id, hash.to_le_bytes()])?;
        } else {
            del.execute([id])?;
        }
    }
    Ok(())
}

// Only duplicate payloads need a reference count. This avoids an index or scan of all
// tile addresses when a handful of payloads are retired.
pub(super) fn share(conn: &Connection, id: i64) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO reroute_shared VALUES (?, 1)
        ON CONFLICT(id) DO UPDATE SET extra = extra + 1",
    )?
    .execute([id])?;
    Ok(())
}

fn revision(conn: &Connection, proof: Option<&str>) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS reroute_revision(proof TEXT); DELETE FROM reroute_revision;",
    )?;
    if let Some(proof) = proof {
        conn.execute("INSERT INTO reroute_revision VALUES (?)", [proof])?;
    }
    Ok(())
}

impl MbTilesSink {
    /// Record the source snapshot in the same transaction as the first tiles.
    pub fn set_revision(&self, proof: &str) -> Result<()> {
        revision(&self.conn, Some(proof))
    }

    /// Install the initial index in the same transaction as the tiles.
    pub fn create_indexed(
        path: &Path,
        info: &crate::ArchiveInfo<'_>,
        settings: &str,
        groups: &Groups,
    ) -> Result<Self> {
        let mut sink = Self::create(path, info)?;
        sink.indexed = true;
        sink.conn.execute_batch(
            "CREATE TABLE reroute_shared (id INTEGER PRIMARY KEY, extra INTEGER NOT NULL);
             CREATE TABLE reroute_settings (settings TEXT NOT NULL);
             CREATE TABLE reroute_groups (id INTEGER PRIMARY KEY, hash BLOB NOT NULL);",
        )?;
        sink.conn
            .execute("INSERT INTO reroute_settings VALUES (?)", [settings])?;
        write_groups(&sink.conn, groups)?;
        Ok(sink)
    }
}

/// A single writer. Closing without committing rolls back both the edits and the index.
#[derive(Debug)]
pub struct Update {
    conn: Connection,
    gzip: bool,
    buf: Vec<u8>,
    changed: usize,
    seen: HashMap<u128, i64>,
}

impl Update {
    /// Older detailed archives only contain group fingerprints.
    pub fn has_sources(path: &Path) -> Result<bool> {
        Ok(
            Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?
                .table_exists(None, "reroute_sources")?,
        )
    }

    /// An exact snapshot match lets detailed updates avoid the geometry scan.
    pub fn matches_revision(path: &Path, proof: &str) -> Result<bool> {
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        if !conn.table_exists(None, "reroute_revision")? {
            return Ok(false);
        }
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM reroute_revision WHERE proof=?)",
            [proof],
            |r| r.get(0),
        )?)
    }

    /// Replace or invalidate the source proof atomically with edited tiles.
    pub fn set_revision(&self, proof: Option<&str>) -> Result<()> {
        revision(&self.conn, proof)
    }

    /// Lock the revision before reading the index and discard unchanged groups.
    pub fn open(path: &Path, settings: &str, gzip: bool, groups: &mut Groups) -> Result<Self> {
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        conn.execute_batch(
            "PRAGMA synchronous=FULL; PRAGMA temp_store=FILE;
            BEGIN IMMEDIATE;",
        )?;
        let old: String = conn
            .query_row("SELECT settings FROM reroute_settings", [], |r| r.get(0))
            .context("missing update index, initialize a new archive with tile update")?;
        ensure!(
            old == settings,
            "tile settings or coverage changed, initialize a new archive with tile update"
        );
        {
            let mut query = conn.prepare("SELECT id, hash FROM reroute_groups")?;
            let mut rows = query.query([])?;
            while let Some(row) = rows.next()? {
                let id = row.get::<_, u32>(0)?;
                let hash = u128::from_le_bytes(row.get(1)?);
                if *groups.entry(id).or_default() == Some(hash) {
                    groups.remove(&id);
                }
            }
        }
        Ok(Self {
            conn,
            gzip,
            buf: Vec::new(),
            changed: 0,
            seen: HashMap::new(),
        })
    }

    /// Replace a tile, or remove it when its last feature vanished. Visit each address once.
    pub fn set(&mut self, tile: TileCoord, data: Option<&[u8]>) -> Result<()> {
        let key = params![tile.z, tile.x, tms_row(tile)];
        let stored = data
            .filter(|d| !d.is_empty())
            .map(|d| stored_bytes(self.gzip, d, &mut self.buf))
            .transpose()?;
        let old = self.conn.prepare_cached(
            "SELECT tile_data_id, tile_data FROM tiles_shallow JOIN tiles_data USING(tile_data_id)
             WHERE zoom_level=? AND tile_column=? AND tile_row=?")?
            .query_row(key, |row| {
                let id = row.get::<_, i64>(0)?;
                Ok((id, Some(row.get_ref(1)?.as_blob()?) == stored))
            })
            .optional()?;
        if let Some((id, same)) = old {
            if same {
                return Ok(());
            }
            retire(&self.conn, id)?;
        } else if stored.is_none() {
            return Ok(());
        }
        if let Some(bytes) = stored {
            let hash = (bytes.len() <= DEDUP_MAX).then(|| XxHash3_128::oneshot(bytes));
            let id = if let Some(&id) = hash.and_then(|h| self.seen.get(&h)) {
                share(&self.conn, id)?;
                id
            } else {
                self.conn
                    .prepare_cached("INSERT INTO tiles_data(tile_data) VALUES (?)")?
                    .execute([bytes])?;
                let id = self.conn.last_insert_rowid();
                // Only newly written coordinates can reference these IDs. Each is visited once.
                if let Some(h) = hash
                    && self.seen.len() < 65_536
                {
                    self.seen.insert(h, id);
                }
                id
            };
            self.conn
                .prepare_cached("INSERT OR REPLACE INTO tiles_shallow VALUES (?,?,?,?)")?
                .execute(params![tile.z, tile.x, tms_row(tile), id])?;
        } else {
            self.conn
                .prepare_cached(
                    "DELETE FROM tiles_shallow WHERE zoom_level=? AND tile_column=? AND tile_row=?",
                )?
                .execute(key)?;
        }
        self.changed += 1;
        Ok(())
    }

    /// Publish tile changes and the corresponding fingerprint changes together.
    pub fn finish(self, groups: &Groups) -> Result<usize> {
        write_groups(&self.conn, groups)?;
        self.conn.execute_batch("COMMIT")?;
        Ok(self.changed)
    }
}

fn retire(conn: &Connection, id: i64) -> Result<()> {
    let shared = conn
        .prepare_cached("UPDATE reroute_shared SET extra = extra - 1 WHERE id = ? RETURNING extra")?
        .query_row([id], |r| r.get::<_, i64>(0))
        .optional()?;
    if shared == Some(0) {
        conn.prepare_cached("DELETE FROM reroute_shared WHERE id = ?")?
            .execute([id])?;
    } else if shared.is_none() {
        conn.prepare_cached("DELETE FROM tiles_data WHERE tile_data_id = ?")?
            .execute([id])?;
    }
    Ok(())
}

impl MbTilesSink {
    /// Keep contributors even when all pieces disappear during merging.
    pub fn add_sources(&self, tile: TileCoord, ids: &[u8]) -> Result<()> {
        put_sources(&self.conn, tile, ids)
    }
}

fn put_sources(conn: &Connection, tile: TileCoord, ids: &[u8]) -> Result<()> {
    let id = i64::try_from(tile.tile_id())?;
    if ids.is_empty() {
        conn.prepare_cached("DELETE FROM reroute_sources WHERE tile=?")?
            .execute([id])?;
    } else {
        conn.prepare_cached("INSERT OR REPLACE INTO reroute_sources VALUES (?,?)")?
            .execute(params![id, ids])?;
    }
    Ok(())
}

impl Update {
    pub fn sources(&self, tile: TileCoord) -> Result<Option<Vec<u8>>> {
        Ok(self
            .conn
            .prepare_cached("SELECT ids FROM reroute_sources WHERE tile=?")?
            .query_row([i64::try_from(tile.tile_id())?], |row| row.get(0))
            .optional()?)
    }

    /// Update the input list even if merging produced identical tile bytes.
    pub fn replace(&mut self, tile: TileCoord, data: Option<&[u8]>, ids: &[u8]) -> Result<()> {
        self.set(tile, data)?;
        if self.sources(tile)?.as_deref().unwrap_or_default() != ids {
            put_sources(&self.conn, tile, ids)?;
        }
        Ok(())
    }
}

impl Update {
    /// Original uncompressed bytes for splicing untouched layers into a revised tile.
    pub fn payload(&self, tile: TileCoord) -> Result<Vec<u8>> {
        let data: Option<Vec<u8>> = self
            .conn
            .prepare_cached(
                "SELECT tile_data FROM tiles WHERE zoom_level=? AND tile_column=? AND tile_row=?",
            )?
            .query_row(params![tile.z, tile.x, tms_row(tile)], |row| row.get(0))
            .optional()?;
        let Some(data) = data else {
            return Ok(Vec::new());
        };
        if !self.gzip {
            return Ok(data);
        }
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut flate2::read::GzDecoder::new(&data[..]), &mut bytes)?;
        Ok(bytes)
    }
}
