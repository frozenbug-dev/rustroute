//! Combined trips: drive or ride to a transfer point, leave the vehicle there, continue on
//! foot (or in any second mode).
//!
//! The trip is a layered graph with a single irreversible transfer. The two layers only
//! meet at the transfer points, so the optimum is the best sum over points of
//! `first(origin → point) + transfer + second(point → destination)`. Both sums come from
//! the same search that answers routes, so every candidate's cost equals the legs that are
//! returned. Choosing the nearest car park greedily can miss the best trip; this cannot.

use anyhow::{Result, ensure};
use serde::Serialize;

use crate::{Coord, Cost, Policy, Route, RouteError};

#[derive(Debug, Clone)]
pub struct TransferPoint {
    pub id: String,
    pub location: Coord,
    /// Time to park and leave the vehicle; counts towards duration and weight.
    pub dwell_ms: u64,
    /// Money converted to weight by the caller's value of time; weight only.
    pub cost_weight: u64,
    /// From an availability snapshot; full points are skipped.
    pub available: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum CandidateStatus {
    Ok,
    Unavailable,
    NoSnap,
    Unreachable,
    /// The second leg exceeds the distance limit.
    TooFar,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Candidate {
    pub id: String,
    pub status: CandidateStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first: Option<Cost>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub second: Option<Cost>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total: Option<Cost>,
}

#[derive(Debug)]
pub struct Trip {
    pub chosen: usize,
    pub candidates: Vec<Candidate>,
    pub total: Cost,
    pub legs: [Route; 2],
}

/// Plan a one-way trip with one transfer. `first` and `second` are the policies for the two
/// legs, built on the same graph.
pub fn combined(
    first: &Policy<'_>,
    second: &Policy<'_>,
    from: Coord,
    to: Coord,
    points: &[TransferPoint],
    radius_m: f64,
    max_second_mm: Option<u64>,
) -> Result<Trip> {
    ensure!(!points.is_empty(), "no transfer points");
    let n = points.len();
    let locations: Vec<Coord> = points.iter().map(|p| p.location).collect();
    let open: Vec<usize> = (0..n).filter(|&i| points[i].available).collect();
    let mut stops = vec![from];
    stops.extend(&locations);
    let firsts = first.matrix(
        &stops,
        &[0],
        &open.iter().map(|i| i + 1).collect::<Vec<_>>(),
        radius_m,
    )?;
    let mut stops = locations;
    stops.push(to);
    let seconds = second.matrix(&stops, &open, &[n], radius_m)?;
    let mut candidates: Vec<Candidate> = points
        .iter()
        .map(|p| Candidate {
            id: p.id.clone(),
            status: CandidateStatus::Unavailable,
            first: None,
            second: None,
            total: None,
        })
        .collect();
    for (k, &i) in open.iter().enumerate() {
        let (a, b) = (&firsts.cells[0][k], &seconds.cells[k][0]);
        let c = &mut candidates[i];
        c.first = a.cost;
        c.second = b.cost;
        c.status = match (a.cost, b.cost) {
            (Some(x), Some(y)) => {
                let p = &points[i];
                c.total = Some(Cost {
                    weight: x.weight + y.weight + p.dwell_ms + p.cost_weight,
                    ms: x.ms + y.ms + p.dwell_ms,
                    mm: x.mm + y.mm,
                });
                if max_second_mm.is_some_and(|limit| y.mm > limit) {
                    CandidateStatus::TooFar
                } else {
                    CandidateStatus::Ok
                }
            }
            _ if firsts.snaps[k + 1].is_none() || seconds.snaps[i].is_none() => {
                CandidateStatus::NoSnap
            }
            _ => CandidateStatus::Unreachable,
        };
    }
    let chosen = (0..n)
        .filter(|&i| candidates[i].status == CandidateStatus::Ok)
        .min_by_key(|&i| {
            let t = candidates[i].total.expect("ok candidates have totals");
            (t.weight, t.ms, t.mm, candidates[i].id.clone())
        })
        .ok_or(RouteError::NoPath)?;
    let point = points[chosen].location;
    let legs = [
        first.route(from, point, radius_m, false, false)?,
        second.route(point, to, radius_m, false, false)?,
    ];
    // One search implementation: the legs must be exactly what the matrices priced.
    let c = &candidates[chosen];
    ensure!(
        c.first.map(|x| x.weight) == Some(legs[0].weight)
            && c.second.map(|x| x.weight) == Some(legs[1].weight),
        "trip legs disagree with the transfer matrix"
    );
    Ok(Trip {
        chosen,
        total: c.total.expect("chosen candidate has a total"),
        candidates,
        legs,
    })
}
