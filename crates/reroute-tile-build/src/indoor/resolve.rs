//! Geometry establishes membership. Only a subset of the members supply picker evidence.
use super::spatial::{Sets, scale};
use super::{
    BTreeMap, BufWriter, File, GeomKind, Geometry, Item, Polygon, Result, WorldGeom, WorldPoint,
    Write, indoor_id,
};
use i_overlay::{
    core::{fill_rule::FillRule, overlay_rule::OverlayRule},
    float::{clip::FloatClip, simplify::SimplifyShape, single::SingleFloatOverlay},
    mesh::float::{stroke::offset::StrokeOffset, style::StrokeStyle},
    string::clip::ClipRule,
};
use reroute_tile_geom::{line_length, point_in_ring, polygons_area, ring_signed_area};
use reroute_tile_shortbread::IndoorComplex;
use serde_json::json;
use std::collections::BTreeSet;

/// Minimum footprint for an area to establish its own venue, in square metres.
const MIN_AREA_M2: f64 = 400.;
/// Fraction of the footprint with real indoor area geometry.
const MIN_COVERAGE: f64 = 0.05;
/// A few isolated businesses inside a tower are not a directory.
const DIRECTORY_SIZE: usize = 3;
/// A connected hallway with destinations can establish a venue without mapped rooms.
const HALL_M: f64 = 20.;

pub(super) struct Audit(pub(super) Option<BufWriter<File>>);
impl Audit {
    pub(super) fn open() -> Result<Self> {
        Ok(Self(
            std::env::var_os("REROUTE_INDOOR_REPORT")
                .map(File::create_new)
                .transpose()?
                .map(BufWriter::new),
        ))
    }
    pub(super) fn finish(self) -> Result<()> {
        if let Some(mut out) = self.0 {
            out.flush()?;
        }
        Ok(())
    }
}

pub(super) struct Complex {
    pub(super) source: u64,
    names: [Option<String>; 5],
    pub(super) levels: Vec<f64>,
    polygons: Vec<Polygon>,
    pub(super) area_m2: f64,
    pub(super) coverage: f64,
    pub(super) underground: bool,
    pub(super) detailed: bool,
}

impl Complex {
    pub(super) fn metadata(&self) -> IndoorComplex<'_> {
        IndoorComplex {
            source: self.source,
            names: self.names.each_ref().map(Option::as_deref),
            levels: &self.levels,
            area_m2: self.area_m2,
            coverage: self.coverage,
            underground: self.underground,
            detailed: self.detailed,
        }
    }
}
impl Geometry for Complex {
    fn build(&self, kind: GeomKind) -> Option<WorldGeom> {
        (kind == GeomKind::Polygon).then(|| WorldGeom::Polygons(self.polygons.clone()))
    }
}

pub(super) struct Resolved {
    pub(super) complexes: Vec<Complex>,
    pub(super) owners: Vec<BTreeMap<u64, u64>>,
}

impl Item {
    fn building(&self) -> bool {
        self.kind == "building"
    }
    fn usable_area(&self) -> bool {
        !self.polygons.is_empty()
            && match self.kind.as_str() {
                "room" | "area" => true,
                "corridor" => self.indoor,
                "platform" => self.indoor || self.below || self.levels.iter().any(|&v| v < 0.),
                _ => false,
            }
    }
    fn subterranean(&self) -> bool {
        self.below || self.levels.last().is_some_and(|v| *v < 0.)
    }
}

/// Normalise winding before a non-zero union. A reversed OSM way must not cancel another.
fn union(shapes: impl IntoIterator<Item = Polygon>) -> Vec<Polygon> {
    let mut shapes: Vec<_> = shapes.into_iter().collect();
    if shapes.is_empty() {
        return shapes;
    }
    for poly in &mut shapes {
        for (i, ring) in poly.iter_mut().enumerate() {
            if (ring_signed_area(ring) > 0.) != (i == 0) {
                ring.reverse();
            }
        }
    }
    shapes.simplify_shape(FillRule::NonZero)
}
fn intersection(a: &[Polygon], b: &[Polygon]) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.;
    }
    polygons_area(&a.overlay(&b, OverlayRule::Intersect, FillRule::EvenOdd))
}

fn contains(p: WorldPoint, poly: &Polygon) -> bool {
    poly.split_first().is_some_and(|(outer, holes)| {
        point_in_ring(p, outer) && !holes.iter().any(|r| point_in_ring(p, r))
    }) || poly.iter().any(|r| {
        r.windows(2).any(|w| {
            let (a, b) = (w[0], w[1]);
            let (x, y) = (b[0] - a[0], b[1] - a[1]);
            let t = (((p[0] - a[0]) * x + (p[1] - a[1]) * y) / (x * x + y * y)).clamp(0., 1.);
            (p[0] - a[0] - t * x).hypot(p[1] - a[1] - t * y) < 0.1
        })
    })
}

/// All overlay computations use ground metres relative to a nearby origin to keep small
/// rooms numerically stable. At Helsinki's latitude Mercator area is about four times too big.
struct Frame {
    origin: WorldPoint,
    metres: f64,
}
impl Frame {
    fn localise(items: &mut [Item]) -> Self {
        // A reversed connector or ring must give the same projection.
        let origin = items
            .iter()
            .flat_map(Item::points)
            .copied()
            .min_by(|a, b| a[1].total_cmp(&b[1]).then_with(|| a[0].total_cmp(&b[0])))
            .expect("a batch contains geometry");
        let frame = Self {
            origin,
            metres: scale(origin[1]),
        };
        for item in items {
            for p in item
                .point
                .iter_mut()
                .chain(&mut item.line)
                .chain(item.polygons.iter_mut().flatten().flatten())
            {
                *p = [0, 1].map(|i| (p[i] - origin[i]) * frame.metres);
            }
        }
        frame
    }
    fn restore(&self, polys: &mut [Polygon]) {
        for p in polys.iter_mut().flatten().flatten() {
            *p = [0, 1].map(|i| self.origin[i] + p[i] / self.metres);
        }
    }
}

#[derive(Clone, Copy)]
struct Hit {
    shell: usize,
    amount: f64,
}

fn hit(item: &Item, other: &Item) -> f64 {
    if let Some(p) = item.point {
        return f64::from(other.polygons.iter().any(|poly| contains(p, poly)));
    }
    if !item.line.is_empty() {
        let rule = ClipRule {
            invert: false,
            boundary_included: false,
        };
        return item
            .line
            .clip_by(&other.polygons, FillRule::EvenOdd, rule)
            .iter()
            .map(|l| line_length(l))
            .sum();
    }
    intersection(&item.polygons, &other.polygons)
}

#[derive(Default)]
struct Floor {
    places: BTreeSet<String>,
    areas: usize,
    halls: Vec<(usize, f64)>,
}

impl Floor {
    fn add(&mut self, i: usize, item: &Item, amount: f64) {
        if item.drawn_bytes == 0 {
            return;
        }
        if let Some(name) = item.destination.clone() {
            self.places.insert(name);
        }
        if item.usable_area() {
            self.areas += 1;
        }
        if item.kind == "corridor" && item.indoor && !item.line.is_empty() {
            self.halls.push((i, amount));
        }
    }
    // Independent stubs on a floor must never add up to a long public hallway.
    fn longest_hall(&self, items: &[Item]) -> f64 {
        let mut sets = Sets::new(self.halls.len());
        let mut nodes = BTreeMap::new();
        for (index, &(i, _)) in self.halls.iter().enumerate() {
            for &node in &items[i].nodes {
                if let Some(other) = nodes.insert(node, index) {
                    sets.join(index, other);
                }
            }
        }
        let mut lengths = vec![0.; self.halls.len()];
        for (index, &(_, length)) in self.halls.iter().enumerate() {
            lengths[sets.root(index)] += length;
        }
        lengths.into_iter().fold(0., f64::max)
    }

    fn useful(&self, hall_m: f64) -> bool {
        // A single named restaurant can occupy a mezzanine once its venue qualifies.
        self.areas > 0 || !self.places.is_empty() || hall_m >= 5.
    }
}

/// Keys are exact bits of finite, zero-normalised levels. Sort numerically only at emission.
type Floors = BTreeMap<u64, Floor>;
fn directory(floors: &Floors) -> bool {
    let mut qualifying = floors.values().filter(|f| f.places.len() >= DIRECTORY_SIZE);
    qualifying
        .next()
        .is_some_and(|first| qualifying.any(|other| other.places != first.places))
}

fn candidates(items: &[Item]) -> Vec<Vec<Hit>> {
    let shells: Vec<_> = items
        .iter()
        .enumerate()
        .filter(|(_, e)| e.building())
        .collect();
    let mut hits = vec![Vec::new(); items.len()];
    for (i, item) in items.iter().enumerate() {
        if item.building() {
            continue;
        }
        for &(j, shell) in &shells {
            // A station must be able to form beneath an unrelated building. A basement
            // room, in contrast, can be part of the retail floors of the building above.
            if !shell.below && (item.below || (item.kind == "platform" && item.subterranean())) {
                continue;
            }
            if item.kind == "corridor"
                && item.subterranean()
                && !shell.below
                && !item.line.is_empty()
                && !item
                    .line
                    .first()
                    .into_iter()
                    .chain(item.line.last())
                    .any(|&p| shell.polygons.iter().any(|poly| contains(p, poly)))
            {
                continue;
            }
            let amount = hit(item, shell);
            if amount > 0. {
                if item.subterranean()
                    && !shell.below
                    && item.usable_area()
                    && amount < polygons_area(&item.polygons) * 0.75
                {
                    continue;
                }
                hits[i].push(Hit { shell: j, amount });
            }
        }
        if hits[i].is_empty() && item.usable_area() {
            hits[i].push(Hit {
                shell: i,
                amount: polygons_area(&item.polygons),
            });
        }
    }
    // A station may have no enclosing building. Attach its details by level and geometry.
    let independent: Vec<_> = hits
        .iter()
        .enumerate()
        .filter_map(|(i, h)| h.first().filter(|a| a.shell == i).map(|_| i))
        .collect();
    for (i, item) in items.iter().enumerate() {
        if item.building() || independent.binary_search(&i).is_ok() {
            continue;
        }
        for &j in &independent {
            if !item.levels.iter().any(|l| items[j].levels.contains(l)) {
                continue;
            }
            let amount = hit(item, &items[j]);
            if amount > 0. {
                hits[i].push(Hit { shell: j, amount });
            }
        }
    }
    hits
}

/// Only join explicit corridors at common OSM nodes on the same level. Neither a geometric
/// line crossing nor an arbitrary footway through the city centre joins two venues.
fn corridors(items: &[Item]) -> Vec<Vec<(usize, u64)>> {
    let mut sets = Sets::new(items.len());
    let mut nodes = BTreeMap::new();
    let mut chains = BTreeMap::<_, Vec<_>>::new();
    let lines = items.iter().enumerate().filter(|(_, e)| {
        e.kind == "corridor"
            && e.explicit
            && !e.subterranean()
            && e.indoor
            && e.levels.len() == 1
            && !e.line.is_empty()
    });
    for (i, e) in lines.clone() {
        let l = e.levels[0].to_bits();
        for &node in &e.nodes {
            if let Some(j) = nodes.insert((node, l), i) {
                sets.join(i, j);
            }
        }
    }
    for (i, e) in lines {
        chains
            .entry(sets.root(i))
            .or_default()
            .push((i, e.levels[0].to_bits()));
    }
    chains.into_values().collect()
}

/// A wing with little evidence may attach to a single destination. It cannot
/// transmit a connection between two otherwise independent venues.
struct Connection {
    sources: Vec<usize>,
    ends: BTreeSet<usize>,
}

fn connections(items: &[Item], hits: &[Vec<Hit>], floors: &[Floors]) -> Vec<Connection> {
    let mut connections = Vec::new();
    // Shared public space can span two overlapping shells without a centreline.
    // A tenant or a wall on the boundary cannot join the buildings.
    for (i, links) in hits.iter().enumerate() {
        let e = &items[i];
        if !matches!(e.kind.as_str(), "area" | "corridor")
            || !e.usable_area()
            || e.subterranean()
            || !e.explicit
        {
            continue;
        }
        for &l in &e.levels {
            let ends = links
                .iter()
                .filter(|h| {
                    h.amount >= 1.
                        && floors[h.shell]
                            .get(&l.to_bits())
                            .is_some_and(|f| f.areas > 1 || !f.places.is_empty())
                })
                .map(|h| h.shell)
                .collect();
            connections.push(Connection {
                sources: vec![i],
                ends,
            });
        }
    }
    for chain in corridors(items) {
        let mut ends = BTreeSet::new();
        for &(i, l) in &chain {
            for h in &hits[i] {
                if h.amount > 0.25
                    && floors[h.shell]
                        .get(&l)
                        .is_some_and(|f| f.areas > 0 || f.places.len() >= 2)
                {
                    ends.insert(h.shell);
                }
            }
        }
        connections.push(Connection {
            sources: chain.into_iter().map(|(i, _)| i).collect(),
            ends,
        });
    }
    connections
}

fn seeds(items: &[Item], hits: &[Vec<Hit>], floors: &[Floors]) -> BTreeSet<usize> {
    let mut areas = BTreeMap::<usize, Vec<usize>>::new();
    for (i, links) in hits.iter().enumerate() {
        if items[i].usable_area() {
            for h in links {
                areas.entry(h.shell).or_default().push(i);
            }
        }
    }
    floors
        .iter()
        .enumerate()
        .filter_map(|(i, f)| {
            if f.is_empty() {
                return None;
            }
            if !items[i].building()
                || directory(f)
                || corridor_supported(f, |_, floor| floor.longest_hall(items))
            {
                return Some(i);
            }
            let area = polygons_area(&items[i].polygons);
            if area < MIN_AREA_M2 {
                return None;
            }
            let geometry = union(
                areas
                    .get(&i)?
                    .iter()
                    .flat_map(|&j| items[j].polygons.iter().cloned()),
            );
            (intersection(&geometry, &items[i].polygons) >= MIN_COVERAGE * area).then_some(i)
        })
        .collect()
}

fn corridor_supported(floors: &Floors, length: impl Fn(&u64, &Floor) -> f64) -> bool {
    floors
        .iter()
        .any(|(l, f)| (f.places.len() >= 2 || f.areas >= 2) && length(l, f) >= HALL_M)
}

#[derive(Default)]
struct Links {
    bridges: BTreeSet<usize>,
    attached: BTreeSet<usize>,
}

fn link(
    items: &[Item],
    hits: &mut [Vec<Hit>],
    sets: &mut Sets,
    audit: &mut Audit,
) -> Result<Links> {
    let mut floors: Vec<Floors> = (0..items.len()).map(|_| Floors::new()).collect();
    let mut free = Vec::new();
    for (i, links) in hits.iter().enumerate() {
        for h in links {
            if h.shell == i {
                free.push(i);
            }
            for &l in &items[i].levels {
                floors[h.shell]
                    .entry(l.to_bits())
                    .or_default()
                    .add(i, &items[i], h.amount);
            }
        }
    }
    for (pos, &a) in free.iter().enumerate() {
        for &b in &free[..pos] {
            if items[a].levels.iter().any(|l| items[b].levels.contains(l))
                && intersection(&items[a].polygons, &items[b].polygons) > 0.01
            {
                sets.join(a, b);
            }
        }
    }
    let links = connections(items, hits, &floors);
    if !links.iter().any(|c| c.ends.len() > 1) && audit.0.is_none() {
        return Ok(Links::default());
    }
    let strong = seeds(items, hits, &floors);
    let mut attachments = BTreeMap::<usize, BTreeSet<usize>>::new();
    for c in &links {
        let mut seeds = c.ends.intersection(&strong).copied();
        if let Some(first) = seeds.next() {
            for j in seeds {
                sets.join(first, j);
            }
            for &j in c.ends.difference(&strong) {
                attachments.entry(j).or_default().insert(first);
            }
        }
    }
    let mut result = Links::default();
    for (i, options) in attachments {
        let roots: BTreeSet<_> = options.into_iter().map(|j| sets.root(j)).collect();
        if roots.len() == 1 {
            result.attached.insert(i);
            sets.join(i, *roots.first().expect("single root"));
        }
    }
    for c in links {
        let seed = c.ends.intersection(&strong).next().copied();
        let joined = seed.is_some_and(|first| {
            c.ends
                .iter()
                .filter(|&&i| sets.root(i) == sets.root(first))
                .count()
                >= 2
        });
        if let Some(out) = &mut audit.0 {
            let report = json!({
                "corridors": c.sources.iter().map(|&i|indoor_id(items[i].source)).collect::<Vec<_>>(),
                "supported": c.ends.iter().map(|&i|indoor_id(items[i].source)).collect::<Vec<_>>(),
                "joined": joined,
                "reason": if joined {"shared indoor space"} else if seed.is_none() {"no seed"} else {"no unambiguous second wing"},
            });
            writeln!(out, "{report}")?;
        }
        let Some(first) = seed.filter(|_| joined) else {
            continue;
        };
        for i in c.sources {
            if items[i].line.is_empty() {
                continue;
            }
            result.bridges.insert(i);
            // Give the section in the gap the same owner as both endpoints.
            hits[i].retain(|h| sets.root(h.shell) == sets.root(first));
            if hits[i].is_empty() {
                hits[i] = vec![Hit {
                    shell: first,
                    amount: line_length(&items[i].line),
                }];
            }
        }
    }
    Ok(result)
}

#[derive(Default)]
struct Group {
    shells: BTreeSet<usize>,
    members: BTreeMap<usize, Vec<u64>>,
    floors: Floors,
    bridges: BTreeSet<usize>,
}

impl Group {
    fn representatives(&self, items: &[Item], links: &Links) -> (usize, usize) {
        let rank = |i: usize| {
            let e = &items[i];
            (
                !links.attached.contains(&i),
                e.building(),
                (polygons_area(&e.polygons) * 100.).round() as u64,
                std::cmp::Reverse(e.source),
            )
        };
        let anchor = *self
            .shells
            .iter()
            .max_by_key(|&&i| rank(i))
            .expect("component has a shell");

        let name = self
            .shells
            .iter()
            .filter(|&&i| items[i].names[0].is_some())
            .max_by_key(|&&i| rank(i))
            .copied()
            .unwrap_or(anchor);
        (anchor, name)
    }

    fn eligible_levels(
        &self,
        detailed: bool,
        lengths: &BTreeMap<u64, f64>,
    ) -> (Vec<f64>, Option<&'static str>) {
        let mut levels: Vec<_> = self
            .floors
            .iter()
            .filter(|(l, f)| f.useful(lengths[l]))
            .map(|(&l, _)| f64::from_bits(l))
            .collect();
        levels.sort_unstable_by(f64::total_cmp);
        let reason = if levels.is_empty() {
            None
        } else if detailed {
            Some("areas")
        } else if directory(&self.floors) {
            Some("directory")
        } else if corridor_supported(&self.floors, |l, _| lengths[l]) {
            Some("corridor")
        } else {
            None
        };
        (levels, reason)
    }

    fn floor_report(
        &self,
        items: &[Item],
        lengths: &BTreeMap<u64, f64>,
        area_m2: f64,
    ) -> Vec<serde_json::Value> {
        self.floors
            .iter()
            .map(|(&l, f)| {
                let on_floor = self
                    .members
                    .iter()
                    .filter(|(i, floors)| items[**i].usable_area() && floors.contains(&l))
                    .flat_map(|(&i, _)| items[i].polygons.iter().cloned());
                let floor_m2 = polygons_area(&union(on_floor));
                json!({
                    "level": f64::from_bits(l), "areas": f.areas, "places": f.places.len(),
                    "corridor_m": lengths[&l], "eligible": f.useful(lengths[&l]),
                    "coverage": (floor_m2 / area_m2).clamp(0.,1.),
                })
            })
            .collect()
    }

    fn build(&self, items: &[Item], links: &Links, audit: &mut Audit) -> Result<Option<Complex>> {
        let (anchor, name) = self.representatives(items, links);
        let primary = &items[anchor];
        let areas = self
            .members
            .keys()
            .copied()
            .filter(|&i| items[i].usable_area());
        let geometry = |i: usize| items[i].polygons.iter().cloned();
        let coverage_shape = union(areas.clone().flat_map(geometry));
        let shells = self.shells.iter().copied().filter(|&i| items[i].building());
        let mut polygons = union(
            shells
                .clone()
                .flat_map(geometry)
                .chain(coverage_shape.iter().cloned()),
        );
        // Quantise once in ground units so inclusive boundaries survive projection roundoff.
        let area_m2 = (polygons_area(&polygons) * 100.).round() / 100.;
        if area_m2 <= 0. {
            return Ok(None);
        }
        let coverage =
            ((polygons_area(&coverage_shape) / area_m2).clamp(0., 1.) * 1e6).round() / 1e6 + 0.;
        let station = self.members.keys().any(|&i| {
            items[i].kind == "platform"
                && items[i].subterranean()
                && items[i].names[0].is_some()
                && items[i].usable_area()
        });
        // Narrow island platforms can be smaller than a building (Tapiola is 376 m²).
        let minimum = if station { 300. } else { MIN_AREA_M2 };
        let detailed = area_m2 >= minimum && coverage >= MIN_COVERAGE;
        let lengths: BTreeMap<_, _> = self
            .floors
            .iter()
            .map(|(&l, f)| (l, f.longest_hall(items)))
            .collect();
        let (levels, reason) = self.eligible_levels(detailed, &lengths);
        let above = union(
            shells
                .chain(areas)
                .filter(|&i| !items[i].subterranean())
                .flat_map(geometry),
        );
        let surface_m2 = (polygons_area(&above) * 100.).round() / 100.;
        let underground = surface_m2 < 0.25 * area_m2
            && self
                .shells
                .iter()
                .chain(self.members.keys())
                .any(|&i| items[i].subterranean());
        if let Some(out) = &mut audit.0 {
            let evidence = self.floor_report(items, &lengths, area_m2);
            let default = IndoorComplex::closest_to_ground(&levels);
            let rejection = reason.is_none().then_some(if levels.is_empty() {
                "no drawable floors"
            } else if area_m2 < minimum {
                "small footprint and insufficient directory or corridor evidence"
            } else {
                "insufficient coverage, directory and corridor evidence"
            });
            let report = json!({
                "id": indoor_id(primary.source), "name": items[name].names[0],
                "reason": reason, "rejection": rejection, "levels": levels, "default_level": default,
                "area_m2": area_m2, "coverage": coverage, "surface_m2": surface_m2,
                "underground": underground, "floors": evidence,
                "shells": self.shells.iter().map(|&i|indoor_id(items[i].source)).collect::<Vec<_>>(),
                "members": self.members.keys().map(|&i|indoor_id(items[i].source)).collect::<Vec<_>>(),
            });
            writeln!(out, "{report}")?;
        }
        if reason.is_none() {
            return Ok(None);
        }
        // Only the discovery fill spans a line's gap. It never counts as mapped area.
        if !self.bridges.is_empty() {
            polygons = union(
                polygons.into_iter().chain(
                    self.bridges
                        .iter()
                        .filter(|&&i| !items[i].line.is_empty())
                        .flat_map(|&i| items[i].line.stroke(StrokeStyle::new(2.), false)),
                ),
            );
        }
        Ok(Some(Complex {
            source: primary.source,
            names: items[name].names.clone(),
            levels,
            polygons,
            area_m2,
            coverage,
            underground,
            detailed,
        }))
    }
}

pub(super) fn resolve(items: &mut [Item], audit: &mut Audit) -> Result<Resolved> {
    let mut result = Resolved {
        owners: vec![BTreeMap::new(); items.len()],
        complexes: Vec::new(),
    };
    if !items.iter().any(|e| e.building() || e.usable_area()) {
        return Ok(result);
    }
    let frame = Frame::localise(items);
    let mut hits = candidates(items);
    let mut sets = Sets::new(items.len());
    let resolved_links = link(items, &mut hits, &mut sets, audit)?;
    let mut groups = BTreeMap::<usize, Group>::new();
    let areas: Vec<_> = items
        .iter()
        .map(|e| (polygons_area(&e.polygons) * 100.).round() as u64)
        .collect();
    for (i, links) in hits.iter().enumerate() {
        for h in links {
            groups
                .entry(sets.root(h.shell))
                .or_default()
                .shells
                .insert(h.shell);
        }
        for &l in &items[i].levels {
            let Some(best) = links
                .iter()
                .filter(|h| items[h.shell].building() || items[h.shell].levels.contains(&l))
                .max_by_key(|h| {
                    let s = &items[h.shell];
                    (
                        s.subterranean() == (l < 0. || items[i].below),
                        (h.amount * 100.).round() as u64,
                        areas[h.shell],
                        std::cmp::Reverse(s.source),
                    )
                })
            else {
                continue;
            };
            let g = groups
                .get_mut(&sets.root(best.shell))
                .expect("registered shell");
            g.members.entry(i).or_default().push(l.to_bits());
            g.floors
                .entry(l.to_bits())
                .or_default()
                .add(i, &items[i], best.amount);
            if resolved_links.bridges.contains(&i) {
                g.bridges.insert(i);
            }
        }
    }
    for g in groups.values() {
        if let Some(mut c) = g.build(items, &resolved_links, audit)? {
            frame.restore(&mut c.polygons);
            for (&i, levels) in &g.members {
                result.owners[i].extend(levels.iter().map(|&l| (l, c.source)));
            }
            result.complexes.push(c);
        }
    }
    Ok(result)
}
