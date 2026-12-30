//! The latest replacement for each object since the retained PBF. A deletion is a tombstone,
//! so a later scan cannot accidentally resurrect an object from the PBF.
use anyhow::{Context, Result, bail, ensure};
use flate2::{Compression, read::MultiGzDecoder, write::GzEncoder};
use osmpbf::RelMemberType;
use quick_xml::{
    Reader, XmlVersion,
    events::{BytesStart, Event},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufRead, BufReader, Write},
    path::Path,
};

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Changes {
    pub nodes: BTreeMap<i64, Option<Object>>,
    pub ways: BTreeMap<i64, Option<Object>>,
    pub relations: BTreeMap<i64, Option<Object>>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Object {
    /// OSM object version when the extract or diff provides one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<i32>,
    /// Original nanodegrees only when E7 would lose source precision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub precise_lat_lon: Option<[i64; 2]>,
    /// Latitude in 1e-7 degrees.
    pub lat: i32,
    /// Longitude in 1e-7 degrees.
    pub lon: i32,
    pub refs: Vec<i64>,
    pub members: Vec<(String, String, i64)>,
    pub tags: BTreeMap<String, String>,
}

impl Object {
    pub(crate) fn coordinates(&mut self, lat: i64, lon: i64) {
        self.lat = (lat / 100) as i32;
        self.lon = (lon / 100) as i32;
        if lat % 100 != 0 || lon % 100 != 0 {
            self.precise_lat_lon = Some([lat, lon]);
        }
    }

    pub fn tags(&self) -> Vec<(&str, &str)> {
        self.tags
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect()
    }

    pub fn members(&self) -> impl Iterator<Item = (Option<&str>, RelMemberType, i64)> {
        self.members.iter().map(|(role, kind, id)| {
            let kind = match kind.as_str() {
                "node" => RelMemberType::Node,
                "way" => RelMemberType::Way,
                _ => RelMemberType::Relation,
            };
            (Some(role.as_str()), kind, *id)
        })
    }
}

fn attr(e: &BytesStart<'_>, key: &str) -> Result<String> {
    Ok(e.try_get_attribute(key)?
        .with_context(|| format!("missing {key}"))?
        .normalized_value(XmlVersion::Implicit1_0)?
        .into_owned())
}

fn coordinate(e: &BytesStart<'_>, key: &str, max: f64) -> Result<i64> {
    let n: f64 = attr(e, key)?.parse()?;
    ensure!(n.abs() <= max, "invalid {key}");
    Ok((n * 1e9).round() as i64)
}

fn child(obj: &mut Object, kind: &str, e: &BytesStart<'_>) -> Result<()> {
    match e.name().as_ref() {
        "tag" => {
            let key = attr(e, "k")?;
            ensure!(
                !key.is_empty() && obj.tags.insert(key, attr(e, "v")?).is_none(),
                "invalid or repeated tag"
            );
        }
        "nd" if kind == "way" => obj.refs.push(attr(e, "ref")?.parse()?),
        "member" if kind == "relation" => {
            let ty = attr(e, "type")?;
            ensure!(
                matches!(ty.as_str(), "node" | "way" | "relation"),
                "invalid member"
            );
            obj.members
                .push((attr(e, "role")?, ty, attr(e, "ref")?.parse()?));
        }
        _ => bail!("unexpected object child"),
    }
    Ok(())
}

impl Changes {
    pub fn fingerprint(&self, base: &str) -> Result<[u8; 32]> {
        let mut hash = Sha256::new();
        hash.update(base);
        serde_json::to_writer(&mut hash, self)?;
        Ok(hash.finalize().into())
    }

    /// Refuse a journal copied from another graph or source checkpoint.
    pub fn verify(&self, base: &str, expected: &str) -> Result<()> {
        if expected == base
            && self.nodes.is_empty()
            && self.ways.is_empty()
            && self.relations.is_empty()
        {
            return Ok(());
        }
        let hash = sha2::digest::Output::<Sha256>::from(self.fingerprint(base)?);
        ensure!(
            format!("{hash:x}") == expected,
            "update journal does not match the previous graph"
        );
        Ok(())
    }

    pub fn load(path: &Path) -> Result<Self> {
        Self::from_saved(File::open(path)?)
    }

    /// Read a compressed overlay embedded in a revision or a tile database.
    pub fn from_saved(reader: impl std::io::Read) -> Result<Self> {
        Ok(serde_json::from_reader(BufReader::new(
            MultiGzDecoder::new(reader),
        ))?)
    }

    pub fn save(&self, out: impl Write) -> Result<()> {
        let mut gz = GzEncoder::new(out, Compression::fast());
        serde_json::to_writer(&mut gz, self)?;
        gz.finish()?;
        Ok(())
    }

    pub fn read(path: &Path) -> Result<Self> {
        Self::from_file(File::open(path)?)
    }

    pub fn from_file(input: File) -> Result<Self> {
        let mut changes = Self::default();
        Self::stream(input, |((kind, id), object), version| {
            let map = match kind {
                crate::Kind::Node => &mut changes.nodes,
                crate::Kind::Way => &mut changes.ways,
                crate::Kind::Relation => &mut changes.relations,
            };
            if let (Some(next), Some(Some(last))) = (version, map.get(&id)) {
                ensure!(
                    last.version.is_none_or(|v| v < next),
                    "stale object version"
                );
            }
            map.insert(id, object);
            Ok(())
        })?;
        Ok(changes)
    }

    /// Stream a verified batch to consumers that only need its dependency keys.
    pub fn stream(
        input: File,
        emit: impl FnMut(crate::Record, Option<i32>) -> Result<()>,
    ) -> Result<()> {
        let mut file = BufReader::new(input);
        if file.fill_buf()?.starts_with(&[31, 139]) {
            Self::parse(BufReader::new(MultiGzDecoder::new(file)), emit)
        } else {
            Self::parse(file, emit)
        }
    }

    /// Validate each OSC document separately while preserving event order across files.
    pub fn stream_files(
        files: impl IntoIterator<Item = File>,
        mut emit: impl FnMut(crate::Record, Option<i32>) -> Result<()>,
    ) -> Result<()> {
        let mut files = files.into_iter().peekable();
        ensure!(files.peek().is_some(), "empty replication batch");
        for file in files {
            Self::stream(file, &mut emit)?;
        }
        Ok(())
    }

    fn parse(
        input: impl BufRead,
        mut emit: impl FnMut(crate::Record, Option<i32>) -> Result<()>,
    ) -> Result<()> {
        let mut xml = Reader::from_reader(input);
        xml.config_mut().expand_empty_elements = true;
        xml.config_mut().trim_text(true);

        let mut stack = Vec::<String>::new();
        let mut buf = Vec::new();
        let mut seen = false;
        let mut object = Object::default();
        let mut id = 0;
        loop {
            match xml.read_event_into(&mut buf)? {
                Event::Start(e) => {
                    let name = e.name();
                    match (stack.len(), name.as_ref()) {
                        (0, "osmChange") if !seen => {
                            ensure!(
                                attr(&e, "version")? == "0.6",
                                "unsupported osmChange version"
                            );
                            seen = true;
                        }
                        (1, "create" | "modify" | "delete") => (),
                        (2, "node" | "way" | "relation") => {
                            id = attr(&e, "id")?.parse()?;
                            ensure!(id > 0, "expected a positive OSM ID");
                            object = Object::default();
                            if e.try_get_attribute("version")?.is_some() {
                                let version = attr(&e, "version")?.parse()?;
                                ensure!(version > 0, "invalid version");
                                object.version = Some(version);
                            }
                            if name.as_ref() == "node" && stack[1] != "delete" {
                                object.coordinates(
                                    coordinate(&e, "lat", 90.)?,
                                    coordinate(&e, "lon", 180.)?,
                                );
                            }
                        }
                        (3, _) => child(&mut object, &stack[2], &e)?,
                        _ => bail!("unexpected osmChange element {name:?}"),
                    }
                    stack.push(name.as_ref().to_owned());
                }
                Event::End(e) => {
                    if stack.len() == 3 {
                        let kind = match e.name().as_ref() {
                            "node" => crate::Kind::Node,
                            "way" => crate::Kind::Way,
                            _ => crate::Kind::Relation,
                        };
                        // A minute can contain a complete one-node way. Keep its
                        // reference even though it cannot form a road segment.
                        ensure!(
                            stack[1] == "delete" || stack[2] != "way" || !object.refs.is_empty(),
                            "way {id} needs its complete node list"
                        );
                        let version = object.version;
                        emit(
                            (
                                (kind, id),
                                (stack[1] != "delete").then(|| std::mem::take(&mut object)),
                            ),
                            version,
                        )?;
                    }
                    stack.pop().context("unexpected closing tag")?;
                }
                Event::Decl(_) | Event::Comment(_) => (),
                Event::Eof => break,
                _ => bail!("unexpected osmChange content"),
            }
            buf.clear();
        }
        ensure!(seen && stack.is_empty(), "incomplete osmChange document");
        Ok(())
    }

    pub fn merge(&mut self, next: Self) {
        self.nodes.extend(next.nodes);
        self.ways.extend(next.ways);
        self.relations.extend(next.relations);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_one_node_way_can_survive_until_the_next_minute_deletes_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("minute.osc");
        let read = |action: &str| {
            std::fs::write(
                &path,
                format!(r#"<osmChange version="0.6">{action}</osmChange>"#),
            )
            .unwrap();
            Changes::read(&path)
        };
        let mut changes = read(
            r#"<create><way id="42" version="1"><nd ref="7"/><tag k="highway" v="unclassified"/></way></create>"#,
        )
        .unwrap();
        let way = changes.ways[&42].as_ref().unwrap();
        assert_eq!(way.refs, [7]);
        assert_eq!(way.tags["highway"], "unclassified");
        assert!(read(r#"<modify><way id="42" version="2"/></modify>"#).is_err());
        changes.merge(read(r#"<delete><way id="42" version="2"/></delete>"#).unwrap());
        assert!(changes.ways[&42].is_none());
    }

    #[test]
    fn compressed_changes_keep_only_the_last_version_and_check_the_trailer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("batch.osc.gz");
        let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
        gz.write_all(
            br#"<osmChange version="0.6">
          <create><node id="1" lat="0" lon="0"/><node id="2" lat="0" lon="1"/></create>
          <modify><node id="1" lat="-1.0000001" lon="2"/></modify>
          <delete><node id="2"/></delete></osmChange>"#,
        )
        .unwrap();
        let mut bytes = gz.finish().unwrap();
        std::fs::write(&path, &bytes).unwrap();
        let changes = Changes::read(&path).unwrap();
        assert_eq!(changes.nodes[&1].as_ref().unwrap().lat, -10_000_001);
        assert!(changes.nodes[&2].is_none());
        bytes.pop();
        std::fs::write(&path, &bytes).unwrap();
        assert!(Changes::read(&path).is_err());
    }
}
