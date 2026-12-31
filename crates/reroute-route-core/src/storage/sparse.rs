//! Read-only compatibility with RR v8. Some rows in its mapped adjacency
//! table are obsolete. The file names their replacements in section 32.
use crate::{ArcId, Graph};
use anyhow::{Context, Result, ensure};
use std::collections::BTreeMap;

/// RR v8 bounds the section to one MiB and at most 16,384 rows.
const MAX_WORDS: usize = 1 << 18;
const MAX_ROWS: usize = 16_384;
/// One bit per low 16 bits of the vertex ID keeps most lookups off the tree.
const WORDS: usize = 1024;

#[derive(Debug)]
pub(crate) struct SparseAdjacency {
    rows: BTreeMap<u32, Vec<ArcId>>,
    mask: [u64; WORDS],
    pub(crate) arc_count: usize,
}

impl SparseAdjacency {
    pub(crate) fn get(&self, i: usize) -> Option<&[ArcId]> {
        if self.mask[i / 64 % WORDS] & (1 << (i % 64)) == 0 {
            return None;
        }
        self.rows.get(&(i as u32)).map(Vec::as_slice)
    }

    pub(super) fn decode(mut words: &[u32], graph: &Graph) -> Result<Self> {
        ensure!(words.len() <= MAX_WORDS, "oversized adjacency section");
        let mut rows = BTreeMap::new();
        let mut mask = [0; WORDS];
        let mut total = graph.arcs.len() as i64;
        while !words.is_empty() {
            ensure!(
                words.len() >= 2 && (words[1] as usize) <= words.len() - 2 && rows.len() < MAX_ROWS,
                "invalid adjacency section"
            );
            let v = words[0];
            let i = v as usize;
            let (row, rest) = words[2..].split_at(words[1] as usize);
            ensure!(
                i < graph.vertices().len()
                    && graph.offsets[i] <= graph.offsets[i + 1]
                    && graph.offsets[i + 1] as usize <= graph.arcs.len()
                    && rows.last_key_value().is_none_or(|(&k, _)| k < v)
                    && row.windows(2).all(|p| p[0] < p[1])
                    && row
                        .iter()
                        .all(|&a| (ArcId(a).segment().0 as usize) < graph.segments().len()),
                "invalid adjacency row"
            );
            total += row.len() as i64 - i64::from(graph.offsets[i + 1] - graph.offsets[i]);
            mask[i / 64 % WORDS] |= 1 << (i % 64);
            rows.insert(v, bytemuck::cast_slice(row).to_vec());
            words = rest;
        }
        Ok(Self {
            rows,
            mask,
            arc_count: u32::try_from(total).context("invalid arc count")? as usize,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ALL, Coord, GraphBuilder, Span, VertexId};

    #[test]
    fn v8_empty_and_nonempty_rows_replace_the_mapped_adjacency() {
        let mut builder = GraphBuilder::default();
        let [a, b] = [1, 2].map(|id| {
            builder
                .vertex(
                    id,
                    Coord {
                        lon_e7: id as i32,
                        lat_e7: 0,
                    },
                    ALL,
                )
                .unwrap()
        });
        builder
            .segment(
                a,
                b,
                Span {
                    way: 1,
                    first: 0,
                    last: 1,
                },
                &[],
                [[40; 3]; 2],
            )
            .unwrap();
        let mut graph = builder.build().unwrap();
        graph.data.format = Some(super::super::SPARSE_ADJACENCY);
        for words in [&[0, 1][..], &[0, 0, 0, 0], &[2, 0], &[0, 1, 2]] {
            assert!(SparseAdjacency::decode(words, &graph).is_err());
        }
        let rows = SparseAdjacency::decode(&[0, 0, 1, 1, 1], &graph).unwrap();
        graph.sparse = Some(Box::new(rows));
        assert_eq!(graph.outgoing(VertexId(0)), []);
        assert_eq!(graph.outgoing(VertexId(1)), [ArcId(1)]);
        assert_eq!(graph.arc_count(), 1);
        let dir = tempfile::tempdir().unwrap();
        assert!(graph.save(&dir.path().join("v4.rr")).is_err());
        assert!(graph.optimize().is_err());
    }
}
