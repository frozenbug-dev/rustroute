//! Live feeds: publish, inspect and roll back revisions, and pin one for a query.
use super::{protect, write_json};
use anyhow::{Context, Result};
use clap::{Args, Subcommand};
use jiff::Timestamp;
use reroute_route_core::{
    Graph, Policy, TripContext,
    live::{Feed, Live, Report, Store},
};
use serde_json::{Value, json};
use std::{fs, io, path::PathBuf, sync::Arc};

#[derive(Args)]
pub(super) struct LiveArgs {
    #[command(subcommand)]
    command: LiveCommand,
}

#[derive(Subcommand)]
enum LiveCommand {
    /// Validate a feed, merge it into the current revision and publish the next one.
    Publish {
        feed: PathBuf,
        #[arg(long)]
        store: PathBuf,
        /// Also match the merged revision against a graph and report quarantined entries.
        #[arg(long)]
        graph: Option<PathBuf>,
    },
    /// List revisions and the current pointer.
    Status {
        #[arg(long)]
        store: PathBuf,
    },
    /// Point the store back at an earlier revision.
    Rollback {
        #[arg(long)]
        store: PathBuf,
        #[arg(long)]
        to: u64,
    },
    /// Write the arcs a revision closes or slows as `GeoJSON`.
    Show {
        graph: PathBuf,
        #[command(flatten)]
        live: LiveFlags,
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
}

/// Flags shared by route, matrix and `live show`.
#[derive(Args, Clone)]
pub(super) struct LiveFlags {
    /// Apply the current revision of this live store.
    #[arg(long, value_name = "DIR")]
    pub live: Option<PathBuf>,
    /// Pin a specific revision instead of the current one.
    #[arg(long, requires = "live")]
    pub live_revision: Option<u64>,
    /// Evaluate observations at this RFC3339 instant. Defaults to the trip instant, else now.
    #[arg(long, requires = "live")]
    pub live_at: Option<String>,
}

impl LiveFlags {
    /// Pin and compile a revision, then attach it to the policy.
    pub(super) fn attach<'g>(
        &self,
        graph: &'g Graph,
        policy: Policy<'g>,
        context: &TripContext,
    ) -> Result<(Policy<'g>, Option<Report>)> {
        let Some(live) = self.compile(graph, context)? else {
            return Ok((policy, None));
        };
        let report = live.report().clone();
        Ok((policy.with_live(Arc::new(live)), Some(report)))
    }

    /// Pin and compile a revision for sharing, if `--live` was given.
    pub(super) fn pinned(&self, graph: &Graph, context: &TripContext) -> Result<Option<Arc<Live>>> {
        Ok(self.compile(graph, context)?.map(Arc::new))
    }

    fn compile(&self, graph: &Graph, context: &TripContext) -> Result<Option<Live>> {
        let Some(dir) = &self.live else {
            return Ok(None);
        };
        let at = match self.live_at.as_ref().or(context.instant.as_ref()) {
            Some(raw) => raw.parse::<Timestamp>().context("invalid live instant")?,
            None => Timestamp::now(),
        };
        let revision = Store::open(dir)?.pin(self.live_revision)?;
        Ok(Some(Live::compile(graph, &revision, at)))
    }
}

pub(super) fn run(args: &LiveArgs) -> Result<()> {
    match &args.command {
        LiveCommand::Publish { feed, store, graph } => {
            let bytes = fs::read(feed).with_context(|| format!("reading {}", feed.display()))?;
            let feed = Feed::parse(&bytes)?;
            let revision = Store::open(store)?.publish(&feed)?;
            let matched = match graph {
                Some(path) => {
                    let graph = Graph::open(path)?;
                    let at = feed.issued_at.parse::<Timestamp>()?;
                    Some(Live::compile(&graph, &revision, at).report().clone())
                }
                None => None,
            };
            write_json(
                io::stdout().lock(),
                &json!({
                    "revision": revision.revision,
                    "parent": revision.parent,
                    "observations": revision.observations.len(),
                    "matched": matched,
                }),
            )
        }
        LiveCommand::Status { store } => {
            write_json(io::stdout().lock(), &Store::open(store)?.status()?)
        }
        LiveCommand::Rollback { store, to } => {
            Store::open(store)?.rollback(*to)?;
            write_json(io::stdout().lock(), &json!({"current": to}))
        }
        LiveCommand::Show {
            graph: path,
            live,
            output,
        } => {
            let graph = Graph::open(path)?;
            let live = live
                .compile(&graph, &TripContext::default())?
                .context("--live is required")?;
            let collection = features(&graph, &live);
            match output {
                Some(out) => {
                    protect(path, out)?;
                    write_json(fs::File::create(out)?, &collection)
                }
                None => write_json(io::stdout().lock(), &collection),
            }
        }
    }
}

/// The arcs a compiled live snapshot closes or slows, as a `GeoJSON` `FeatureCollection` whose
/// `live` member is the snapshot's report. `live show` and `GET /live/features` both answer this.
pub(super) fn features(graph: &Graph, live: &Live) -> Value {
    let features: Vec<_> = live
        .affected()
        .into_iter()
        .map(|(arc, closed, speed)| {
            let segment = &graph.segments()[arc.segment().0 as usize];
            let mut shape: Vec<[f64; 2]> = graph
                .shape(arc.segment())
                .iter()
                .map(|c| c.position())
                .collect();
            if arc.reverse() {
                shape.reverse();
            }
            json!({
                "type": "Feature",
                "properties": {
                    "kind": if closed { "closure" } else { "speed" },
                    "way": segment.span.way,
                    "reverse": arc.reverse(),
                    "speed_kmh": speed,
                    "observations": live.sources(arc),
                    "stroke": if closed { "#d7191c" } else { "#fdae61" },
                },
                "geometry": {"type": "LineString", "coordinates": shape},
            })
        })
        .collect();
    json!({
        "type": "FeatureCollection",
        "live": live.report(),
        "features": features,
    })
}
