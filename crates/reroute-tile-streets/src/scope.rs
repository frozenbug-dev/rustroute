//! Which part of a network has to be drawn. A tile's network reaches well past the tile,
//! because a junction outside decides where a road inside is cut. Only its cuts are needed
//! there, not its shapes.
use crate::{
    Crossing, Frame, RoadSegment, StructureKind, crossings::Bounds, junction::stretch,
    tunnel::APPROACH,
};
use reroute_tile_core::WorldPoint;
use reroute_tile_geom::{Ring, line_length};
use std::collections::BTreeSet;

type Point = [f64; 2];

/// Shapes this close to the tile are still drawn, in metres. Some rules look at a whole piece
/// of paint, such as the one that drops crumbs under 25 cm.
const CONTEXT: f64 = 10.;
/// How far a crossing looks around its line, in metres: it moves up to 9 m along the road,
/// follows a rounded corner for 4 m and cuts lane lines 1.8 m to either side.
const CROSSING: f64 = 20.;
/// How far a crossing can be from lane arrows it moves, in metres: the last arrows before it
/// stand clear of it, and those before them stand 30 m further back.
const ARROWS: f64 = 45.;
/// An approach to a tunnel stops half a path's width before a road, in metres.
const HALF_PATH: f64 = 15.;

/// What a tile shows, and the places outside it that decide what that looks like.
#[derive(Debug)]
pub(crate) struct Scope {
    tile: Bounds,
    /// One metre in world coordinates.
    metre: f64,
    beyond: Vec<Bounds>,
    /// Roads with lane arrows that can show in the tile.
    arrows: Vec<Bounds>,
}

impl Scope {
    /// `tile` is what the tile can show, including its buffer: left, top, right and bottom.
    pub(crate) fn new(
        tile: [f64; 4],
        segments: &[RoadSegment<'_>],
        crossings: &[Crossing],
    ) -> Self {
        let metre = 1. / Frame::new([tile[0], tile[1]]).scale;
        let corners = [[tile[0], tile[1]], [tile[2], tile[3]]];
        let tile = Bounds::new(&corners, CONTEXT * metre);
        let arrows = segments
            .iter()
            .filter(|s| s.section.turns.iter().any(Option::is_some))
            .map(|s| Bounds::new(s.line, 0.))
            .filter(|b| b.overlaps(&tile))
            .collect();
        let mut scope = Self {
            tile,
            metre,
            beyond: Vec::new(),
            arrows,
        };
        // All bars of a crossing are spaced from its middle, so it needs both its curbs.
        let crossings = crossings
            .iter()
            .filter(|c| scope.needs(c))
            .map(|c| Bounds::new(&c.line, CROSSING * metre));
        // A raised path hidden under a road all along gets no heights, so that takes all of it.
        let decks = segments
            .iter()
            .filter(|s| s.section.walking_path() && s.section.structure.raised())
            .map(|s| Bounds::new(s.line, (s.section.reach() + CONTEXT) * metre))
            .filter(|b| b.overlaps(&scope.tile));
        // A tunnel's portal ends where the path in front of it meets a road.
        let tunnels = segments
            .iter()
            .filter(|s| s.section.structure.kind == StructureKind::Tunnel)
            .flat_map(|s| s.nodes)
            .collect::<BTreeSet<_>>();
        let approaches = segments
            .iter()
            .filter(|s| !tunnels.is_empty() && s.section.walking_path())
            .flat_map(|s| [(s, 0), (s, 1)])
            .filter(|(s, end)| tunnels.contains(&s.nodes[*end]))
            .filter_map(|(s, end)| approach(s.line, end, metre))
            .filter(|b| b.overlaps(&scope.tile));
        let beyond = crossings
            .chain(decks)
            .chain(approaches)
            .filter(|b| !scope.tile.contains(b))
            .collect();
        scope.beyond = beyond;
        scope
    }

    fn boxes(&self) -> impl Iterator<Item = &Bounds> {
        std::iter::once(&self.tile).chain(&self.beyond)
    }

    /// Whether a crossing can show in the tile, or move lane arrows there.
    pub(crate) fn needs(&self, crossing: &Crossing) -> bool {
        let within = |reach| {
            let around = Bounds::new(&crossing.line, reach * self.metre);
            self.tile.overlaps(&around)
        };
        within(CROSSING)
            || within(ARROWS) && self.arrows.iter().any(|road| road.meets(&crossing.line))
    }

    /// Whether a line can show in the scope, with everything up to `reach` metres beside it.
    pub(crate) fn meets(&self, line: &[WorldPoint], reach: f64) -> bool {
        let bounds = Bounds::new(line, reach * self.metre);
        self.boxes().any(|b| b.overlaps(&bounds))
    }

    /// The stretch of a local line that can show in the scope, with everything up to `reach`
    /// metres beside it. One more piece at either end keeps the corners there the same as on
    /// the whole line.
    pub(crate) fn crop<'l>(
        &self,
        frame: &Frame,
        line: &'l [Point],
        reach: f64,
    ) -> Option<&'l [Point]> {
        let boxes = self
            .boxes()
            .map(|b| b.local(frame, reach))
            .collect::<Vec<_>>();
        let near = |s: &[Point]| boxes.iter().any(|b| passes(s, b));
        let first = line.windows(2).position(near)?;
        let last = line.windows(2).rposition(near)?;
        Some(&line[first.saturating_sub(1)..(last + 3).min(line.len())])
    }
}

/// The ground in front of a tunnel, along the path that starts there.
fn approach(line: &[WorldPoint], end: usize, metre: f64) -> Option<Bounds> {
    let frame = Frame::new(*line.first()?);
    let mut local = line.iter().map(|&p| frame.local(p)).collect::<Ring>();
    if end == 1 {
        local.reverse();
    }
    let near = stretch(&local, 0., line_length(&local).min(APPROACH + HALF_PATH));
    Some(Bounds::new(&frame.line(&near), CONTEXT * metre))
}

/// Whether a straight piece passes through a box: left, bottom, right and top.
fn passes(piece: &[Point], area: &[f64; 4]) -> bool {
    let (mut from, mut to) = (0_f64, 1_f64);
    (0..2).all(|i| {
        let (a, d) = (piece[0][i], piece[1][i] - piece[0][i]);
        let (low, high) = (area[i], area[i + 2]);
        if d == 0. {
            return (low..=high).contains(&a);
        }
        let (s, t) = ((low - a) / d, (high - a) / d);
        from = from.max(s.min(t));
        to = to.min(s.max(t));
        from <= to
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Connectivity, CrossSection, Network, Signal, Structure,
        network::render_network_with_connectivity,
        tests::{Dice, frame},
        trim, tunnel_portals,
    };
    use reroute_tile_geom::{clip_line, clip_polygons, polygons_area};
    use std::collections::BTreeMap;

    #[test]
    fn a_piece_can_pass_a_box_without_ending_in_it() {
        let area = [0., 0., 10., 10.];
        assert!(passes(&[[-5., 5.], [15., 6.]], &area));
        assert!(passes(&[[3., 3.], [4., 4.]], &area));
        assert!(!passes(&[[-5., 5.], [5., 16.]], &area));
        assert!(!passes(&[[11., -5.], [11., 15.]], &area));
    }

    #[test]
    fn a_window_shows_the_same_with_and_without_its_surroundings() {
        for seed in 0..6 {
            let town = Town::new(seed);
            let whole = town.render(None);
            for i in 0..16 {
                let [x, y] = [i % 4, i / 4].map(|n| f64::from(n) * 80. - 20.);
                let found = town.difference(&whole, [x, y, x + 80., y + 80.]);
                assert_eq!(found, None, "town {seed}, window {i}");
            }
        }
    }

    #[test]
    fn a_portal_ends_at_a_road_outside_the_window() {
        let mut town = Town::default();
        town.add(SUBWAY, [1, 2], &[[-20., 0.], [0., 0.]]);
        town.add(PATH, [2, 3], &[[0., 0.], [60., 0.]]);
        town.add(CARRIAGEWAY, [4, 5], &[[45., -40.], [45., 40.]]);
        let whole = town.render(None);
        assert_eq!(tunnel_portals(&town.segments(), &whole).len(), 1);
        assert_eq!(town.difference(&whole, [-30., -20., 20., 20.]), None);
    }

    #[test]
    fn a_path_on_a_bridge_shows_outside_the_window() {
        let mut town = Town::default();
        town.add(DECK, [1, 2], &[[-60., 0.], [60., 0.]]);
        // Only the last 20 m are not under the road.
        let path = (0..=14).map(|i| [f64::from(i) * 10. - 60., 0.]);
        town.add(FOOTBRIDGE, [1, 3], &path.collect::<Vec<_>>());
        let whole = town.render(None);
        assert!(whole.roads[1].is_some());
        assert_eq!(town.difference(&whole, [-30., -20., 0., 20.]), None);
    }

    #[test]
    fn a_crossing_ends_on_a_junction_outside_the_window() {
        let mut town = Town::default();
        // Six lanes, and two more right beside them with a junction under the crossing.
        town.add(BOULEVARD, [1, 2], &[[0., -60.], [0., 60.]]);
        town.add(CARRIAGEWAY, [3, 4], &[[13., -60.], [13., 0.]]);
        town.add(CARRIAGEWAY, [4, 5], &[[13., 0.], [13., 60.]]);
        town.add(CARRIAGEWAY, [4, 6], &[[13., 0.], [70., 0.]]);
        town.zebra([[-14., 4.], [20., 4.]], None);
        let whole = town.render(None);
        assert_eq!(whole.crossings[0].polygons.len(), 30);
        assert_eq!(town.difference(&whole, [-60., -20., -7., 20.]), None);
    }

    #[test]
    fn lane_arrows_keep_clear_of_a_crossing_outside_the_window() {
        let mut town = Town::default();
        town.add(TURNS, [1, 2], &[[-100., 0.], [60., 0.]]);
        town.add(CARRIAGEWAY, [2, 3], &[[60., 0.], [120., 0.]]);
        town.add(CARRIAGEWAY, [2, 4], &[[60., 0.], [60., 60.]]);
        town.zebra([[45., -12.], [45., 12.]], Some([45., 0.]));
        let whole = town.render(None);
        // The last arrows end 2.4 m before the crossing, and the ones before them 30 m earlier.
        let arrows = &whole.roads[0].as_ref().unwrap().arrows;
        let places = arrows.iter().map(|a| frame().local(a.point)[0]);
        let places = places.collect::<Vec<_>>();
        assert_eq!(places.len(), 4);
        assert!((places[1] - 10.).abs() < 0.2, "{places:?}");
        assert_eq!(town.difference(&whole, [-30., -20., 11., 20.]), None);
    }

    type Tags = &'static [(&'static str, &'static str)];

    const CARRIAGEWAY: Tags = &[("highway", "primary"), ("oneway", "yes"), ("lanes", "2")];
    const BOULEVARD: Tags = &[("highway", "primary"), ("oneway", "yes"), ("lanes", "6")];
    const TURNS: Tags = &[
        ("highway", "primary"),
        ("oneway", "yes"),
        ("lanes", "2"),
        ("turn:lanes", "left|through"),
    ];
    const DECK: Tags = &[
        ("highway", "primary"),
        ("lanes", "2"),
        ("bridge", "yes"),
        ("layer", "1"),
    ];
    const PATH: Tags = &[("highway", "footway")];
    const FOOTBRIDGE: Tags = &[("highway", "footway"), ("bridge", "yes"), ("layer", "1")];
    const SUBWAY: Tags = &[("highway", "footway"), ("tunnel", "yes"), ("layer", "-1")];
    const STREETS: [Tags; 11] = [
        &[
            ("highway", "residential"),
            ("sidewalk", "both"),
            ("parking:both", "lane"),
        ],
        &[("highway", "primary"), ("lanes", "4"), ("sidewalk", "both")],
        &[
            ("highway", "secondary"),
            ("lanes", "3"),
            ("lanes:forward", "2"),
            ("turn:lanes:forward", "left|through;right"),
            ("cycleway:right", "track"),
        ],
        &[
            ("highway", "tertiary"),
            ("oneway", "yes"),
            ("lanes", "2"),
            ("cycleway:right", "lane"),
            ("sidewalk", "right"),
        ],
        &[("highway", "service")],
        &[
            ("highway", "residential"),
            ("tunnel", "yes"),
            ("layer", "-1"),
        ],
        &[("highway", "cycleway")],
        &[("highway", "steps")],
        PATH,
        DECK,
        DECK,
    ];

    /// Roads and paths in metres.
    #[derive(Default)]
    struct Town {
        last_node: i64,
        nodes: Vec<[i64; 2]>,
        lines: Vec<Ring>,
        sections: Vec<CrossSection>,
        signals: Vec<Signal>,
        crossings: Vec<Crossing>,
    }

    impl Town {
        /// A few crooked blocks with everything that looks at its surroundings: junctions of
        /// all shapes, forks, short roads, crossings, traffic lights, bridges and tunnels.
        fn new(seed: u64) -> Self {
            const SIDE: usize = 5;
            let mut dice = Dice(seed);
            let corners = (0..SIDE * SIDE)
                .map(|i| [i % SIDE, i / SIDE].map(|n| n as f64 * 70. + dice.roll(-20., 20.)))
                .collect::<Vec<_>>();
            let mut town = Self {
                last_node: corners.len() as i64,
                ..Self::default()
            };
            for (i, &a) in corners.iter().enumerate() {
                let east = (i % SIDE + 1 < SIDE).then_some(i + 1);
                for j in east.into_iter().chain([i + SIDE]) {
                    if let Some(&b) = corners.get(j) {
                        town.street(&mut dice, [i, j].map(|n| n as i64 + 1), [a, b]);
                    }
                }
            }
            for tags in [SUBWAY, FOOTBRIDGE, SUBWAY, FOOTBRIDGE] {
                let middle = [0, 1].map(|_| dice.roll(0., 280.));
                let (angle, length) = (dice.roll(0., 6.), dice.roll(25., 90.));
                let at = |along: f64| {
                    [
                        middle[0] + along * angle.cos(),
                        middle[1] + along * angle.sin(),
                    ]
                };
                let [a, b, c, d] = [0; 4].map(|_| town.node());
                town.add(PATH, [a, b], &[at(-10. - length), at(-10.)]);
                town.add(tags, [b, c], &[at(-10.), at(10.)]);
                town.add(PATH, [c, d], &[at(10.), at(10. + length)]);
            }
            town
        }

        fn node(&mut self) -> i64 {
            self.last_node += 1;
            self.last_node
        }

        /// One block of a random street, or two carriageways.
        fn street(&mut self, dice: &mut Dice, [from, to]: [i64; 2], [a, b]: [Point; 2]) {
            let d = [b[0] - a[0], b[1] - a[1]];
            let length = d[0].hypot(d[1]);
            let aside = |p: Point, by: f64| [p[0] - by * d[1] / length, p[1] + by * d[0] / length];
            let line = (0..=6).map(|i| {
                let along = f64::from(i) / 6.;
                let bend = if i % 6 == 0 { 0. } else { dice.roll(-1.5, 1.5) };
                aside([a[0] + along * d[0], a[1] + along * d[1]], bend)
            });
            let line = line.collect::<Ring>();
            let tags = STREETS[dice.roll(0., STREETS.len() as f64) as usize];
            match dice.roll(0., 5.) as usize {
                0 => {
                    let apart = dice.roll(3., 9.);
                    let [right, mut left] = [-apart, apart].map(|by| {
                        let inner = line[1..6].iter().map(|&p| aside(p, by));
                        [a].into_iter().chain(inner).chain([b]).collect::<Ring>()
                    });
                    left.reverse();
                    self.add(CARRIAGEWAY, [from, to], &right);
                    self.add(CARRIAGEWAY, [to, from], &left);
                }
                1 => {
                    let node = self.node();
                    self.add(tags, [from, node], &line[..=3]);
                    self.add(tags, [node, to], &line[3..]);
                }
                _ => self.add(tags, [from, to], &line),
            }
            if dice.roll(0., 1.) < 0.5 {
                let tags = [("highway", "traffic_signals"), ("direction", "forward")];
                let light = Signal::read(frame().world(line[5]), &tags);
                self.signals.extend(light);
            }
            let p = line[dice.roll(1., 6.) as usize];
            let across = [aside(p, -12.), aside(p, 12.)];
            match dice.roll(0., 4.) as usize {
                0 => self.zebra(across, Some(p)),
                1 => self.zebra(across, None),
                _ => {}
            }
        }

        /// As in the tile build, paths never form junctions with roads.
        fn add(&mut self, tags: Tags, nodes: [i64; 2], line: &[Point]) {
            let section = CrossSection::read(tags).unwrap();
            let sign = if section.is_path() { -1 } else { 1 };
            self.nodes.push(nodes.map(|n| sign * n));
            self.lines.push(frame().line(line));
            self.sections.push(section);
        }

        fn zebra(&mut self, line: [Point; 2], node: Option<Point>) {
            self.crossings.push(Crossing {
                way_id: self.crossings.len() as i64,
                structure: Structure::default(),
                line: frame().line(&line),
                at: node.map(|p| frame().world(p)),
                mapped: true,
            });
        }

        fn segments(&self) -> Vec<RoadSegment<'_>> {
            let roads = self.nodes.iter().zip(&self.lines).zip(&self.sections);
            roads
                .map(|((&nodes, line), section)| RoadSegment {
                    nodes,
                    line,
                    section,
                    signals: &self.signals,
                    crossings: &[],
                })
                .collect()
        }

        fn render(&self, window: Option<[f64; 4]>) -> Network {
            render_network_with_connectivity(
                &self.segments(),
                &self.crossings,
                &Connectivity::default(),
                |i| i as i64,
                window,
            )
        }

        /// Draws only what a window shows, and returns something that looks different there when
        /// everything is drawn. The window goes from its left and bottom to its right and top.
        fn difference(&self, whole: &Network, [x0, y0, x1, y1]: [f64; 4]) -> Option<String> {
            let ([left, bottom], [right, top]) = (frame().world([x0, y0]), frame().world([x1, y1]));
            let part = self.render(Some([left, top, right, bottom]));
            let [part, whole] = [&part, whole].map(|network| self.shown(network, [x0, y0, x1, y1]));
            part.keys().chain(whole.keys()).find_map(|name| {
                let [a, b] = [&part, &whole].map(|m| m.get(name).copied().unwrap_or(0.));
                ((a - b).abs() > 0.001).then(|| format!("{name}: {a} instead of {b}"))
            })
        }

        /// What tiles take from a network, cut to a window: areas in square metres, lines in
        /// metres, and points by their distance from a corner, so that a moved one counts too.
        fn shown(&self, network: &Network, window: [f64; 4]) -> BTreeMap<String, f64> {
            let local = |l: &[WorldPoint]| l.iter().map(|&p| frame().local(p)).collect::<Ring>();
            let segments = self.segments();
            let (mut areas, mut lines, mut points) = (Vec::new(), Vec::new(), Vec::new());
            let mut amounts = BTreeMap::new();
            for (node, j) in &network.junctions {
                areas.push((format!("junction {node}"), &j.carriageway));
                areas.push((format!("corners {node}"), &j.sidewalk));
                areas.extend(j.strips.iter().map(|(k, a)| (format!("{k:?} {node}"), a)));
                lines.extend(j.markings.iter().map(|(k, l)| (format!("{k:?} {node}"), l)));
                lines.extend(j.edges.iter().map(|l| (format!("edge {node}"), l)));
            }
            for (i, (s, road)) in segments.iter().zip(&network.roads).enumerate() {
                let Some(road) = road else { continue };
                let parts = s.section.parts.iter().zip(&road.parts);
                let arrows = road.arrows.iter();
                areas.push((format!("road {i}"), &road.surface));
                areas.extend(parts.map(|(p, a)| (format!("{:?} of road {i}", p.kind), a)));
                lines.extend(
                    road.markings
                        .iter()
                        .map(|(k, l)| (format!("{k:?} of road {i}"), l)),
                );
                points.extend(arrows.map(|a| (format!("{} on road {i}", a.turn), a.point)));
                if s.section.structure.edged() {
                    lines.extend(road.edges.iter().map(|l| (format!("edge of road {i}"), l)));
                }
                // The heights along a bridge are spaced between its cuts.
                let [start, end] = road.trims;
                if s.section.structure.raised()
                    && let Some(deck) = trim(&local(s.line), start, end)
                    && !clip_line(&deck, window).is_empty()
                {
                    amounts.insert(format!("start of road {i}"), 1. + start);
                    amounts.insert(format!("end of road {i}"), 1. + end);
                }
            }
            for c in &network.crossings {
                areas.push((format!("zebra {}", c.way_id), &c.polygons));
            }
            for p in tunnel_portals(&segments, network) {
                points.extend(
                    p.points
                        .iter()
                        .map(|&at| (format!("portal {}", p.node), at)),
                );
            }
            for (name, area) in areas {
                let area = area.iter().map(|p| p.iter().map(|r| local(r)).collect());
                let area = clip_polygons(&area.collect::<Vec<_>>(), window);
                *amounts.entry(name).or_default() += polygons_area(&area);
            }
            for (name, line) in lines {
                let pieces = clip_line(&local(line), window);
                let length = pieces.iter().map(|piece| line_length(piece));
                *amounts.entry(name).or_default() += length.sum::<f64>();
            }
            for (name, point) in points {
                let [x, y] = frame().local(point);
                let (x, y) = (x - window[0], y - window[1]);
                if x.min(y) >= 0. && x <= window[2] - window[0] && y <= window[3] - window[1] {
                    *amounts.entry(name).or_default() += x.hypot(y);
                }
            }
            amounts
        }
    }
}
