//! Departure-time requests: typical speeds and the live timeline behind `depart_at`.
use super::route::read_json;
use anyhow::{Context, Result, ensure};
use clap::Args;
use reroute_route_core::{
    Graph, Mode, Policy, Profile, TripContext,
    live::{Live, Store},
    predict::{self, Prediction, Typical},
};
use std::{path::PathBuf, sync::Arc};

/// Typical speeds for departure-time requests, shared by route, matrix and serve.
#[derive(Args, Clone)]
pub(super) struct TypicalFlag {
    /// Typical speeds by local time of week (schema 1 JSON), used when a request sets
    /// `depart_at`.
    #[arg(long, value_name = "FILE")]
    pub typical: Option<PathBuf>,
}

impl TypicalFlag {
    pub(super) fn load(&self) -> Result<Option<Arc<Typical>>> {
        self.typical
            .as_deref()
            .map(|path| {
                let t: Typical = read_json(path)?;
                t.validate()?;
                Ok(Arc::new(t))
            })
            .transpose()
    }
}

/// Where a departure-time request finds typical speeds and live revisions.
#[derive(Clone, Default)]
pub(super) struct Sources {
    pub typical: Option<Arc<Typical>>,
    pub store: Option<PathBuf>,
    pub revision: Option<u64>,
}

/// Build the prediction for a request with `depart_at`, and evaluate OSM conditions at the
/// departure instant in a known zone.
pub(super) fn prepare(
    graph: &Graph,
    mode: Mode,
    (depart_at, horizon_min): (Option<&str>, Option<u32>),
    context: &mut TripContext,
    sources: &Sources,
) -> Result<Option<Arc<Prediction>>> {
    let Some(depart_at) = depart_at else {
        ensure!(horizon_min.is_none(), "horizon_min needs depart_at");
        return Ok(None);
    };
    let (depart, horizon) = predict::departure(depart_at, horizon_min)?;
    match &context.instant {
        None => context.instant = Some(depart.to_string()),
        Some(raw) => ensure!(
            raw.parse::<jiff::Timestamp>().ok() == Some(depart),
            "context.instant must equal depart_at or be omitted"
        ),
    }
    if context.timezone.is_none() {
        context.timezone = Some(
            sources
                .typical
                .as_ref()
                .map(|t| t.timezone.clone())
                .context("depart_at needs context.timezone or a typical speed file")?,
        );
    }
    let revision = sources
        .store
        .as_deref()
        .map(|dir| Store::open(dir)?.pin(sources.revision))
        .transpose()?;
    Ok(Some(Arc::new(Prediction::new(
        graph,
        mode,
        depart,
        horizon,
        sources.typical.as_deref(),
        revision.as_ref(),
    )?)))
}

/// A request's own policy: with its departure-time prediction, else with the live snapshot.
pub(super) fn own_policy<'g>(
    graph: &'g Graph,
    profile: &Profile,
    context: &TripContext,
    prediction: Option<&Arc<Prediction>>,
    live: Option<Arc<Live>>,
) -> Result<Policy<'g>> {
    let policy = graph.policy(profile, context)?;
    Ok(match (prediction, live) {
        (Some(p), _) => policy.with_prediction(Arc::clone(p))?,
        (None, Some(l)) => policy.with_live(l),
        (None, None) => policy,
    })
}

pub(super) fn time_model(prediction: Option<&Arc<Prediction>>) -> &'static str {
    if prediction.is_some() {
        "time_dependent"
    } else {
        "snapshot"
    }
}
