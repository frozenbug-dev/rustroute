//! Portable CSV exports. `base` keeps semantic inputs; `evaluated` lists legal states.
use crate::{Graph, Policy, SegmentId, State, VertexId, policy::Phase};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    fs::{self, File},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
};

pub const SCHEMA: u32 = 1;
const ATTRIBUTION: &str =
    "© OpenStreetMap contributors, ODbL 1.0 (https://www.openstreetmap.org/copyright)";

/// One CSV table that hashes and counts what it writes.
struct Table {
    name: &'static str,
    out: BufWriter<File>,
    hash: Sha256,
    rows: u64,
}

impl Table {
    fn create(dir: &Path, name: &'static str, header: &[&str]) -> Result<Self> {
        let mut t = Self {
            name,
            out: BufWriter::with_capacity(1 << 16, File::create(dir.join(name))?),
            hash: Sha256::new(),
            rows: 0,
        };
        t.line(&header.join(","))?;
        t.rows = 0;
        Ok(t)
    }

    fn line(&mut self, line: &str) -> Result<()> {
        self.hash.update(line.as_bytes());
        self.hash.update(b"\n");
        self.out.write_all(line.as_bytes())?;
        self.out.write_all(b"\n")?;
        self.rows += 1;
        Ok(())
    }

    fn finish(mut self) -> Result<TableInfo> {
        self.out.flush()?;
        Ok(TableInfo {
            file: self.name,
            rows: self.rows,
            sha256: format!("{:x}", self.hash.finalize()),
        })
    }
}

/// Quote a text field per RFC 4180 when needed.
fn text(value: &str) -> String {
    if value.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_owned()
    }
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TableInfo {
    pub file: &'static str,
    pub rows: u64,
    pub sha256: String,
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
struct Manifest<'a> {
    schema: u32,
    view: &'static str,
    graph_format: u32,
    source_sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    profile_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mode: Option<crate::Mode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    context: Option<&'a crate::TripContext>,
    #[serde(skip_serializing_if = "Option::is_none")]
    live: Option<&'a crate::live::Report>,
    time_model: &'static str,
    units: Units,
    coordinates: &'static str,
    diagnostics: &'a crate::Diagnostics,
    tables: Vec<TableInfo>,
    caveats: &'static [&'static str],
    attribution: &'static str,
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
struct Units {
    length: &'static str,
    duration: &'static str,
    weight: &'static str,
    speed: &'static str,
    coordinate: &'static str,
}

const UNITS: Units = Units {
    length: "mm",
    duration: "ms",
    weight: "profile units (ms unless the profile changes weight)",
    speed: "km/h",
    coordinate: "degrees * 1e7 (WGS84)",
};

/// Write into a private sibling directory, then rename it into place.
fn publish(out: &Path, write: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    let parent = out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    ensure!(
        !out.exists() || fs::read_dir(out)?.next().is_none() || out.join("manifest.json").exists(),
        "refusing to replace {}: not an export directory",
        out.display()
    );
    let tmp = tempfile::Builder::new()
        .prefix(".export-")
        .tempdir_in(parent)?;
    write(tmp.path())?;
    let staged: PathBuf = tmp.keep();
    if out.exists() {
        fs::remove_dir_all(out)?;
    }
    fs::rename(&staged, out).with_context(|| format!("publishing {}", out.display()))?;
    Ok(())
}

impl Graph {
    /// Topology and semantic inputs, without evaluating any policy.
    ///
    /// Shortest paths over `arcs.csv` alone ignore turn restrictions. Use the evaluated view
    /// or model `restrictions.csv` yourself.
    pub fn export_base(&self, out: &Path) -> Result<()> {
        publish(out, |dir| {
            let mut tables = Vec::new();
            let mut t = Table::create(
                dir,
                "vertices.csv",
                &["vertex", "node", "lat_e7", "lon_e7", "pass_modes"],
            )?;
            for (i, v) in self.vertices().iter().enumerate() {
                t.line(&format!(
                    "{i},{},{},{},{}",
                    v.node,
                    v.coord.lat_e7,
                    v.coord.lon_e7,
                    modes(v.pass)
                ))?;
            }
            tables.push(t.finish()?);

            let mut t = Table::create(dir, "classes.csv", &["class", "tags_json"])?;
            for (i, (facts, _)) in self.data.classes.iter().enumerate() {
                t.line(&format!(
                    "{},{}",
                    i + 1,
                    text(&serde_json::to_string(facts)?)
                ))?;
            }
            tables.push(t.finish()?);

            let mut seg = Table::create(
                dir,
                "segments.csv",
                &[
                    "segment",
                    "way",
                    "first_ref",
                    "last_ref",
                    "from_vertex",
                    "to_vertex",
                    "length_mm",
                    "class",
                ],
            )?;
            let mut shapes =
                Table::create(dir, "shapes.csv", &["segment", "seq", "lat_e7", "lon_e7"])?;
            for (i, s) in self.segments().iter().enumerate() {
                seg.line(&format!(
                    "{i},{},{},{},{},{},{},{}",
                    s.span.way, s.span.first, s.span.last, s.from.0, s.to.0, s.length_mm, s.class
                ))?;
                for (k, p) in self.shape(SegmentId(i as u32)).iter().enumerate() {
                    shapes.line(&format!("{i},{k},{},{}", p.lat_e7, p.lon_e7))?;
                }
            }
            tables.push(seg.finish()?);
            tables.push(shapes.finish()?);

            tables.push(self.arcs_table(dir)?);
            tables.push(self.restrictions_table(dir)?);
            manifest(dir, self, "base", None, tables)
        })
    }

    fn arcs_table(&self, dir: &Path) -> Result<TableInfo> {
        // Potential adjacency: every direction some mode might use. Policies narrow it.
        let mut t = Table::create(
            dir,
            "arcs.csv",
            &[
                "arc",
                "segment",
                "reverse",
                "from_vertex",
                "to_vertex",
                "potential_car_kph",
                "potential_bike_kph",
                "potential_walk_kph",
            ],
        )?;
        for (i, s) in self.segments().iter().enumerate() {
            for reverse in [false, true] {
                if !s.enabled(reverse) {
                    continue;
                }
                let (a, b) = s.ends(reverse);
                let k = s.speeds[usize::from(reverse)];
                t.line(&format!(
                    "{},{i},{},{},{},{},{},{}",
                    SegmentId(i as u32).arc(reverse).0,
                    u8::from(reverse),
                    a.0,
                    b.0,
                    k[0],
                    k[1],
                    k[2]
                ))?;
            }
        }
        t.finish()
    }

    fn restrictions_table(&self, dir: &Path) -> Result<TableInfo> {
        let mut t = Table::create(
            dir,
            "restrictions.csv",
            &["relation", "kind", "modes", "seq", "arc", "condition"],
        )?;
        for r in self.restrictions() {
            let condition = r
                .condition
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?
                .unwrap_or_default();
            for (k, arc) in r.arcs.iter().enumerate() {
                t.line(&format!(
                    "{},{},{},{k},{},{}",
                    r.relation,
                    if r.only { "only" } else { "no" },
                    modes(r.modes),
                    arc.0,
                    text(&condition)
                ))?;
            }
        }
        t.finish()
    }
}

fn modes(mask: u8) -> String {
    let names: Vec<&str> = [(1, "car"), (2, "bike"), (4, "walk")]
        .into_iter()
        .filter(|(b, _)| mask & b != 0)
        .map(|(_, n)| n)
        .collect();
    names.join("|")
}

fn phase(p: Phase) -> &'static str {
    match p {
        Phase::Origin => "origin",
        Phase::Public => "public",
        Phase::Destination => "destination",
    }
}

fn manifest(
    dir: &Path,
    graph: &Graph,
    view: &'static str,
    policy: Option<(&Policy<'_>, &crate::Profile, &crate::TripContext)>,
    tables: Vec<TableInfo>,
) -> Result<()> {
    let m = Manifest {
        schema: SCHEMA,
        view,
        graph_format: graph.format_version(),
        source_sha256: graph.source_sha256(),
        profile_sha256: policy.map(|p| p.1.digest()),
        mode: policy.map(|p| p.0.mode),
        context: policy.map(|p| p.2),
        time_model: "snapshot",
        live: policy
            .and_then(|p| p.0.live())
            .map(crate::live::Live::report),
        units: UNITS,
        coordinates: "WGS84 lat_e7/lon_e7 integers",
        diagnostics: graph.diagnostics(),
        tables,
        caveats: if view == "base" {
            &[
                "arcs.csv lists potential adjacency. Evaluate access, conditions and restrictions before routing.",
                "Restriction arcs reference arcs.csv. An 'only' sequence obliges its listed continuation.",
            ]
        } else {
            &[
                "Only legal transitions for this mode, profile and context are listed.",
                "Start at a vertex with the initial transitions (empty from_state). Any state whose head_vertex is the goal is accepting.",
                "Legs begin without turn history, like a service stop. Partial traversals from mid-segment snaps are not included.",
            ]
        },
        attribution: ATTRIBUTION,
    };
    let mut f = BufWriter::new(File::create(dir.join("manifest.json"))?);
    serde_json::to_writer_pretty(&mut f, &m)?;
    f.write_all(b"\n")?;
    f.flush()?;
    Ok(())
}

impl Policy<'_> {
    /// Every reachable legal state and transition for this policy, in breadth-first order
    /// from the vertex departures. State IDs are assigned in discovery order.
    pub fn export_evaluated(
        &self,
        out: &Path,
        profile: &crate::Profile,
        context: &crate::TripContext,
    ) -> Result<()> {
        let graph = self.graph;
        publish(out, |dir| {
            let mut states = Table::create(
                dir,
                "states.csv",
                &[
                    "state",
                    "arc",
                    "segment",
                    "reverse",
                    "tail_vertex",
                    "head_vertex",
                    "history",
                    "phase",
                ],
            )?;
            let mut moves = Table::create(
                dir,
                "transitions.csv",
                &[
                    "from_state",
                    "from_vertex",
                    "to_state",
                    "arc",
                    "way",
                    "length_mm",
                    "duration_ms",
                    "weight",
                ],
            )?;
            let mut ids: HashMap<State, u32> = HashMap::new();
            let mut queue = VecDeque::new();
            let mut error = None;
            for v in 0..graph.vertices().len() {
                self.departures(VertexId(v as u32), |t| {
                    let r = intern(graph, &mut ids, t.to, &mut states, &mut queue).and_then(|to| {
                        moves.line(&format!(
                            ",{v},{to},{},{},{},{},{}",
                            t.to.arc.0,
                            graph.segment(t.to.arc).span.way,
                            t.length_mm,
                            t.duration_ms,
                            t.weight
                        ))
                    });
                    if let Err(e) = r {
                        error.get_or_insert(e);
                    }
                });
            }
            while let Some(s) = queue.pop_front() {
                let from = ids[&s];
                self.successors(s, |t| {
                    let r = intern(graph, &mut ids, t.to, &mut states, &mut queue).and_then(|to| {
                        moves.line(&format!(
                            "{from},,{to},{},{},{},{},{}",
                            t.to.arc.0,
                            graph.segment(t.to.arc).span.way,
                            t.length_mm,
                            t.duration_ms,
                            t.weight
                        ))
                    });
                    if let Err(e) = r {
                        error.get_or_insert(e);
                    }
                });
            }
            if let Some(e) = error {
                return Err(e);
            }
            let tables = vec![states.finish()?, moves.finish()?];
            manifest(
                dir,
                graph,
                "evaluated",
                Some((self, profile, context)),
                tables,
            )
        })
    }
}

fn intern(
    graph: &Graph,
    ids: &mut HashMap<State, u32>,
    s: State,
    states: &mut Table,
    queue: &mut VecDeque<State>,
) -> Result<u32> {
    if let Some(&id) = ids.get(&s) {
        return Ok(id);
    }
    let id = u32::try_from(ids.len()).context("too many states")?;
    ids.insert(s, id);
    let (tail, head) = graph.segment(s.arc).ends(s.arc.reverse());
    states.line(&format!(
        "{id},{},{},{},{},{},{},{}",
        s.arc.0,
        s.arc.segment().0,
        u8::from(s.arc.reverse()),
        tail.0,
        head.0,
        s.history,
        phase(s.phase)
    ))?;
    queue.push_back(s);
    Ok(id)
}
