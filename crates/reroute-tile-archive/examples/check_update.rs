//! Compare every uncompressed tile with a fresh build without holding either archive in memory.
//! Run `cargo run --release -p reroute-tile-archive --example check_update -- FRESH UPDATED.mbtiles`.

use pmtiles::{Compression, PmTilesReader};
use reroute_tile_core::TileCoord;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::path::PathBuf;

use anyhow::{Context, Result, ensure};
use reroute_tile_archive::{ArchiveFormat, TileFormat, for_each_tile, summarize};
use rusqlite::{Connection, OpenFlags, params};

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1).map(PathBuf::from);
    let fresh = args.next().context("missing reference archive")?;
    let updated = args.next().context("missing updated MBTiles archive")?;
    let reference = summarize(&fresh)?;
    ensure!(
        reference.format == summarize(&updated)?.format,
        "different tile encodings"
    );
    let conn = Connection::open_with_flags(updated, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    conn.execute_batch("BEGIN; PRAGMA cache_size=-32768;")?;
    let expected: i64 =
        conn.query_row("SELECT count(*) FROM tiles_shallow", [], |row| row.get(0))?;
    let mut query = conn.prepare(
        "SELECT tile_data FROM tiles WHERE zoom_level=? AND tile_column=? AND tile_row=?",
    )?;
    let mut count = 0i64;
    let mut decoded = Vec::new();
    visit(&fresh, reference.format, |tile, bytes| {
        let row = (1u32 << tile.z) - 1 - tile.y;
        let mut rows = query.query(params![tile.z, tile.x, row])?;
        let stored = rows
            .next()?
            .with_context(|| format!("missing {tile:?}"))?
            .get_ref(0)?
            .as_blob()?;
        let data = match reference.format {
            TileFormat::Mlt => stored,
            TileFormat::Mvt => {
                decoded.clear();
                flate2::read::GzDecoder::new(stored).read_to_end(&mut decoded)?;
                &decoded
            }
        };
        ensure!(bytes == data, "different tile bytes at {tile:?}");
        count += 1;
        Ok(())
    })?;
    ensure!(
        expected == count,
        "updated archive has {expected} tiles, expected {count}"
    );
    Ok(())
}

// A lookup by tile ID can read and inflate the same leaf directory thousands of times.
// For our uncompressed MLT archives, use the offset already in each directory entry.
fn visit(
    path: &Path,
    format: TileFormat,
    mut check: impl FnMut(TileCoord, &[u8]) -> Result<()>,
) -> Result<()> {
    if format == TileFormat::Mlt && ArchiveFormat::of(path)? == ArchiveFormat::PmTiles {
        let reader = PmTilesReader::new_with_path(path)?;
        if reader.get_header().tile_compression == Compression::None {
            let mut file = BufReader::with_capacity(1 << 20, File::open(path)?);
            let mut pos = 0;
            let mut data = Vec::new();
            for entry in reader.entries() {
                let entry = entry?;
                let start = reader.get_header().data_offset() + entry.offset();
                if pos != start {
                    file.seek(SeekFrom::Start(start))?;
                }
                data.resize(entry.length() as usize, 0);
                file.read_exact(&mut data)?;
                pos = start + u64::from(entry.length());
                for id in entry.iter_coords() {
                    check(TileCoord::from_tile_id(id.value()), &data)?;
                }
            }
            return Ok(());
        }
    }
    for_each_tile(path, |_, tile, bytes| check(tile, bytes))
}
