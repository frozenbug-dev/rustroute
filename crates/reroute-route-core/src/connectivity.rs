use crate::GraphBuilder;
pub(crate) use reroute_streets::Movement;

impl GraphBuilder {
    /// Record lane guidance by OSM ID so renumbering the graph cannot change it.
    pub fn add_connectivity(&mut self, via: i64, from: i64, to: i64, text: &str) {
        if let Some(movement) = Movement::parse(from, to, text) {
            self.connectivity.entry(via).or_default().push(movement);
        }
    }
}

pub(crate) fn start(
    movements: &[Movement],
    from: i64,
    to: i64,
    total: usize,
    n: usize,
    split: bool,
) -> Option<usize> {
    let mut matching = movements.iter().filter(|m| m.ways() == (from, to));
    let first = matching.next()?.start(total, n, split)?;
    matching
        .all(|m| m.start(total, n, split) == Some(first))
        .then_some(first)
}

pub(crate) fn fan(movements: &[Movement], from: i64, to: i64, n: usize, total: usize) -> bool {
    let mut matching = movements.iter().filter(|m| m.ways() == (from, to));
    let Some(first) = matching.next() else {
        return false;
    };
    n + 1 == total && first.fans_out(n, total) && matching.all(|m| m == first)
}
