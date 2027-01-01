//! Constrain paint to surfaces after both have been rounded to the tile grid.
use crate::{Polygon, bbox, clip_polygons, quantize_polygon, ring_signed_area};
use i_overlay::{
    core::{fill_rule::FillRule, overlay_rule::OverlayRule},
    float::{simplify::SimplifyShape, single::SingleFloatOverlay},
    mesh::float::{
        outline::offset::OutlineOffset,
        style::{LineJoin, OutlineStyle},
    },
};
use reroute_tile_core::TileGeom;

type TilePolygon = Vec<Vec<[i32; 2]>>;

fn float_polygon(p: &TilePolygon) -> Polygon {
    p.iter()
        .map(|r| r.iter().map(|p| p.map(f64::from)).collect())
        .collect()
}

/// Drop holes smaller than `smallest`, in square units of the input. Where neighbouring areas
/// share an edge, rounding leaves hundreds of holes a few micrometres wide along it. None can
/// be seen, but insetting turns each into a blob as wide as the inset, and the union of that
/// many overlapping blobs can take minutes.
pub fn fill_pinholes(polygons: &mut [Polygon], smallest: f64) {
    for polygon in polygons {
        let mut exterior = true;
        polygon.retain(|ring| {
            std::mem::take(&mut exterior) || ring_signed_area(ring).abs() >= smallest
        });
    }
}

/// Quantized surfaces on one level of one tile.
#[derive(Debug, Default)]
pub struct TileMask {
    surfaces: Vec<([f64; 2], [f64; 2], Polygon)>,
}

impl TileMask {
    pub fn add(&mut self, geometry: &TileGeom) {
        if let TileGeom::Polygons(polygons) = geometry {
            for polygon in polygons {
                let p = float_polygon(polygon);
                let (min, max) = bbox(&p[0]);
                self.surfaces.push((min, max, p));
            }
        }
    }

    /// Leave space for rounding intersection vertices by half a grid unit per axis.
    pub fn clip(&self, paint: &mut Vec<TilePolygon>) {
        let subject: Vec<_> = paint.iter().map(float_polygon).collect();
        let mut lo = [f64::INFINITY; 2];
        let mut hi = [f64::NEG_INFINITY; 2];
        for p in &subject {
            let (min, max) = bbox(&p[0]);
            for i in 0..2 {
                lo[i] = lo[i].min(min[i]);
                hi[i] = hi[i].max(max[i]);
            }
        }
        // Wide enough to keep the inset along the edges of the clip away from the paint.
        let near = [lo[0] - 3., lo[1] - 3., hi[0] + 3., hi[1] + 3.];
        let nearby: Vec<_> = self
            .surfaces
            .iter()
            .filter(|(min, max, _)| (0..2).all(|i| min[i] <= hi[i] + 1. && max[i] >= lo[i] - 1.))
            .flat_map(|(_, _, p)| clip_polygons(std::slice::from_ref(p), near))
            .collect();
        let mut footprint = nearby.simplify_shape(FillRule::NonZero);
        // One grid cell: paint over a gap that small does not show.
        fill_pinholes(&mut footprint, 1.);
        let mask = footprint.outline(&OutlineStyle::new(-0.8).line_join(LineJoin::Round(0.15)));
        *paint = subject
            .overlay(&mask, OverlayRule::Intersect, FillRule::NonZero)
            .iter()
            .filter_map(|p| quantize_polygon(p, 0, 0, 1.))
            // Discard slivers that collapse across a narrow gap when rounded.
            .filter(|p| {
                float_polygon(p)
                    .overlay(&footprint, OverlayRule::Difference, FillRule::NonZero)
                    .is_empty()
            })
            .collect();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paint_stops_at_a_gap_in_the_quantized_road() {
        let mut mask = TileMask::default();
        mask.add(&TileGeom::Polygons(vec![
            vec![vec![[0, 0], [20, 0], [20, 10], [0, 10]]],
            vec![vec![[0, 11], [20, 10], [20, 20], [0, 20]]],
        ]));
        let mut paint = vec![vec![vec![[3, 2], [8, 2], [8, 18], [3, 18]]]];
        mask.clip(&mut paint);
        assert_eq!(paint.len(), 2);
        for piece in paint {
            assert!(piece[0].iter().all(|p| p[1] <= 10) || piece[0].iter().all(|p| p[1] >= 11));
        }
    }

    #[test]
    fn paint_runs_on_over_a_pinhole_between_two_roads() {
        // The roads overlap at both ends. Between x = 10 and 19, rounding leaves a hole under
        // a tenth of a grid cell wide.
        let mut mask = TileMask::default();
        mask.add(&TileGeom::Polygons(vec![
            vec![vec![[0, 0], [20, 0], [20, 11], [0, 10]]],
            vec![vec![[0, 9], [1, 10], [19, 11], [20, 10], [20, 21], [0, 21]]],
        ]));
        let mut paint = vec![vec![vec![[12, 2], [17, 2], [17, 18], [12, 18]]]];
        let whole = paint.clone();
        mask.clip(&mut paint);
        assert_eq!(paint.len(), 1);
        assert_eq!(float_area(&paint), float_area(&whole));
    }

    fn float_area(polygons: &[TilePolygon]) -> f64 {
        crate::polygons_area(&polygons.iter().map(float_polygon).collect::<Vec<_>>())
    }
}
