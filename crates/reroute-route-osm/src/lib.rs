//! OSM PBF reading for rustroute.
mod build;
mod restriction;
mod survey;

pub use build::{
    BuildOptions, build, update, update_shared, update_shared_file, update_shared_files,
    update_with_index,
};
pub use reroute_osm::Changes;
use reroute_osm::spill;
pub use survey::{Survey, survey};

use std::path::Path;

use osmpbf::{Element, ElementReader};

/// Element counts from one pass over a PBF file.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Counts {
    pub nodes: u64,
    pub ways: u64,
    pub relations: u64,
}

impl std::ops::Add for Counts {
    type Output = Self;

    fn add(self, rhs: Self) -> Self {
        Self {
            nodes: self.nodes + rhs.nodes,
            ways: self.ways + rhs.ways,
            relations: self.relations + rhs.relations,
        }
    }
}

/// Counts the nodes, ways and relations in a PBF file, in parallel.
pub fn count(path: &Path) -> Result<Counts, osmpbf::Error> {
    ElementReader::from_path(path)?.par_map_reduce(
        |element| match element {
            Element::Node(_) | Element::DenseNode(_) => Counts {
                nodes: 1,
                ..Counts::default()
            },
            Element::Way(_) => Counts {
                ways: 1,
                ..Counts::default()
            },
            Element::Relation(_) => Counts {
                relations: 1,
                ..Counts::default()
            },
        },
        Counts::default,
        |a, b| a + b,
    )
}
