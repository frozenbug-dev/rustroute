//! Stop matrices and the evaluated state graph shared by exports and embedded solvers.
use crate::{
    ArcId, Cancel, Coord, Policy, Snap, VertexId,
    policy::{Approach, Phase},
    search::{Cost, Lean, Targets},
};
use anyhow::Result;
use rayon::prelude::*;
use serde::Serialize;
use std::collections::HashMap;

/// Why a matrix cell has no value. A failed snap is not a proof that no path exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum CellStatus {
    Ok,
    Unreachable,
    NoSnap,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Cell {
    pub status: CellStatus,
    pub cost: Option<Cost>,
}

/// Row-major costs. Each value describes the same chosen least-weight path.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Matrix {
    pub snaps: Vec<Option<Snap>>,
    pub sources: Vec<usize>,
    pub destinations: Vec<usize>,
    pub cells: Vec<Vec<Cell>>,
}

impl Policy<'_> {
    /// Snap every stop once, then run one many-target search per distinct source snap.
    ///
    /// Each leg starts without turn history, as at a service stop where the vehicle can
    /// leave in any legal direction (`reset_at_service`).
    pub fn matrix(
        &self,
        stops: &[Coord],
        sources: &[usize],
        destinations: &[usize],
        radius_m: f64,
    ) -> Result<Matrix> {
        self.matrix_until(stops, sources, destinations, radius_m, &self.cancel)
    }

    /// Like [`Policy::matrix`], with a per-call cancellation.
    pub fn matrix_until(
        &self,
        stops: &[Coord],
        sources: &[usize],
        destinations: &[usize],
        radius_m: f64,
        cancel: &Cancel,
    ) -> Result<Matrix> {
        self.matrix_rows(stops, sources, destinations, radius_m, false, cancel)
    }

    /// Price departures in the direction of arrival from the previous distinct
    /// stop in list order. Each approach is routed independently. Its cost is
    /// excluded from the row, and selecting a subset of rows never changes it.
    pub fn matrix_continuing_until(
        &self,
        stops: &[Coord],
        sources: &[usize],
        destinations: &[usize],
        radius_m: f64,
        cancel: &Cancel,
    ) -> Result<Matrix> {
        self.matrix_rows(stops, sources, destinations, radius_m, true, cancel)
    }

    fn matrix_rows(
        &self,
        stops: &[Coord],
        sources: &[usize],
        destinations: &[usize],
        radius_m: f64,
        continuing: bool,
        cancel: &Cancel,
    ) -> Result<Matrix> {
        let snaps: Vec<Option<Snap>> = stops.par_iter().map(|&c| self.snap(c, radius_m)).collect();
        let position = |i: usize| snaps[i].map(|s| s.position(self.graph));
        let mut indices = HashMap::new();
        let columns: Vec<_> = destinations
            .iter()
            .map(|&i| {
                let pos = position(i)?;
                let next = indices.len() as u32;
                Some(*indices.entry(pos).or_insert(next))
            })
            .collect();
        let targets = Targets::new(indices);

        // Runs of coincident stops share their last nonempty approach. An
        // unsnapped predecessor leaves no approach to use for this source.
        let mut previous = Vec::new();
        if continuing {
            let mut last = None;
            for i in 0..stops.len() {
                if i > 0 && position(i - 1) != position(i) {
                    last = Some(i - 1);
                }
                previous.push(last);
            }
        }
        // Identical snaps with different incoming legs can have different rows.
        let mut first = HashMap::new();
        let rows: Vec<_> = sources
            .iter()
            .enumerate()
            .map(|(i, &s)| {
                let approach = match previous.get(s).copied().flatten() {
                    Some(p) => Some(position(p)?),
                    None => None,
                };
                let source = (approach, position(s)?);
                Some((source, *first.entry(source).or_insert(i)))
            })
            .collect();
        let no_snap = Cell {
            status: CellStatus::NoSnap,
            cost: None,
        };
        let mut cells = rows
            .par_iter()
            .enumerate()
            .map_init(
                || Lean::new(self),
                |scratch, (i, &source)| -> Result<Vec<Cell>> {
                    let Some((pos, first)) = source else {
                        return Ok(vec![no_snap; destinations.len()]);
                    };
                    if i != first {
                        return Ok(Vec::new());
                    }
                    let costs = self.costs(scratch, pos, &targets, cancel)?;
                    Ok(columns
                        .iter()
                        .map(|&index| {
                            let Some(j) = index else { return no_snap };
                            let cost = costs[j as usize];
                            Cell {
                                status: if cost.is_some() {
                                    CellStatus::Ok
                                } else {
                                    CellStatus::Unreachable
                                },
                                cost,
                            }
                        })
                        .collect())
                },
            )
            .collect::<Result<Vec<_>>>()?;
        for (i, row) in rows.into_iter().enumerate() {
            if let Some((_, first)) = row
                && first != i
            {
                let (priced, rest) = cells.split_at_mut(i);
                rest[0].clone_from(&priced[first]);
            }
        }
        Ok(Matrix {
            snaps,
            sources: sources.to_vec(),
            destinations: destinations.to_vec(),
            cells,
        })
    }
}

/// A search state: the arc just traversed, the longest active restriction prefix and
/// the destination-access phase. Two states on the same arc can have different futures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct State {
    pub arc: ArcId,
    pub history: u32,
    pub phase: Phase,
}

/// A legal move onto `arc`, paying its full traversal.
#[derive(Debug, Clone, Copy, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Transition {
    pub to: State,
    pub length_mm: u32,
    pub duration_ms: u64,
    pub weight: u64,
}

impl Policy<'_> {
    /// Legal first traversals for a trip that starts exactly at `vertex`.
    pub fn departures(&self, vertex: VertexId, mut f: impl FnMut(Transition)) {
        for &arc in self.graph.outgoing(vertex) {
            if let Ok((metric, history, phase)) =
                self.transition(Approach::Start, 0, Phase::Origin, arc)
            {
                f(self.full(arc, history, phase, &metric));
            }
        }
    }

    /// Legal continuations from `state`, honouring barriers, turn history and access.
    pub fn successors(&self, state: State, mut f: impl FnMut(Transition)) {
        let head = self.head(state);
        if !self.pass(head) {
            return;
        }
        for &arc in self.graph.outgoing(head) {
            if let Ok((metric, history, phase)) = self.transition(
                Approach::Junction(state.arc),
                state.history,
                state.phase,
                arc,
            ) {
                f(self.full(arc, history, phase, &metric));
            }
        }
    }

    /// The vertex reached at the end of the state's arc.
    pub fn head(&self, state: State) -> VertexId {
        self.graph.segment(state.arc).ends(state.arc.reverse()).1
    }

    fn full(
        &self,
        arc: ArcId,
        history: u32,
        phase: Phase,
        metric: &crate::profile::Metric,
    ) -> Transition {
        let length_mm = self.graph.segment(arc).length_mm;
        let (duration_ms, weight) = metric.cost(0, length_mm);
        Transition {
            to: State {
                arc,
                history,
                phase,
            },
            length_mm,
            duration_ms,
            weight,
        }
    }
}
