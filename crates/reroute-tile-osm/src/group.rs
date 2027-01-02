//! One group of the packed node store: the locations of the nodes among 64 consecutive ids.
//!
//! Nodes with consecutive ids are mostly close together, so a group stores its first location and
//! then the step from each node to the next. Most steps need few bits, but uploads made at the
//! same time take turns with the ids, so nearly every group has a few steps across a continent.
//! Each axis therefore packs the low bits of all its steps at the width that makes it smallest,
//! and keeps the high bits of the few longer ones apart ("patched frame of reference", as in
//! Planetiler's compact node map and in osmflow). On the planet the steps take 4.3 bytes per node
//! this way, 4.7 as varints, and 5.6 when the longest sets the width of them all.
//!
//! Layout (little endian), zero-padded to a multiple of [`UNIT`] bytes:
//! - `nodes: u8`, from 1 to 64
//! - which ids have a node: below 8 nodes a byte with the place of each, below 64 a `u64` with a
//!   bit for each, and nothing when all 64 do
//! - the first location: `lon: i32`, `lat: i32`, in 1e-7 degrees
//! - for a second node and more, the zigzag steps in longitude, then those in latitude: `width:
//!   u8`, `long steps: u8`, the low `width` bits of every step, and if there are long steps
//!   `high width: u8`, the place of each (a byte) and the high bits of each

/// Ids per group: one `u64` bitmap.
pub(crate) const GROUP: i64 = 64;
/// Groups start at multiples of this many bytes, so that the size of any group fits a byte.
pub(crate) const UNIT: usize = 4;
/// The most bytes a group can take.
pub(crate) const LONGEST: usize = u8::MAX as usize * UNIT;
/// [`decode`] reads eight bytes at a time and may look this far past the end of a group.
pub(crate) const PADDING: usize = 8;

/// `[lon, lat]` in 1e-7 degrees.
type Location = [i32; 2];

/// Appends the nodes of one group, sorted by id, to `out`.
pub(crate) fn encode(nodes: &[(i64, Location)], out: &mut Vec<u8>) {
    let start = out.len();
    let place = |id: i64| id.rem_euclid(GROUP) as u8;
    out.push(nodes.len() as u8);
    if nodes.len() < 8 {
        out.extend(nodes.iter().map(|n| place(n.0)));
    } else if nodes.len() < 64 {
        let bitmap = nodes.iter().fold(0u64, |bits, n| bits | 1 << place(n.0));
        out.extend_from_slice(&bitmap.to_le_bytes());
    }
    for axis in nodes[0].1 {
        out.extend_from_slice(&axis.to_le_bytes());
    }
    if nodes.len() > 1 {
        for axis in 0..2 {
            let mut steps = [0; 63];
            let steps = &mut steps[..nodes.len() - 1];
            for (step, pair) in steps.iter_mut().zip(nodes.windows(2)) {
                *step = zigzag(pair[1].1[axis].wrapping_sub(pair[0].1[axis]));
            }
            encode_steps(steps, out);
        }
    }
    out.resize(start + (out.len() - start).next_multiple_of(UNIT), 0);
}

fn encode_steps(steps: &[u32], out: &mut Vec<u8>) {
    let (width, high_width) = widths(steps);
    let long = |step: &u32| high_bits(*step, width) != 0;
    out.push(width as u8);
    out.push(steps.iter().filter(|s| long(s)).count() as u8);
    pack(steps.iter().map(|s| s & low_mask(width)), width, out);
    if high_width > 0 {
        out.push(high_width as u8);
        out.extend((0u8..).zip(steps).filter(|(_, s)| long(s)).map(|(i, _)| i));
        let high = steps.iter().filter(|s| long(s));
        pack(high.map(|&s| high_bits(s, width)), high_width, out);
    }
}

/// The width of the low bits that takes the fewest bytes, and of the high bits the longest step
/// has left.
fn widths(steps: &[u32]) -> (u32, u32) {
    let mut of_width = [0; 33];
    for step in steps {
        of_width[(u32::BITS - step.leading_zeros()) as usize] += 1;
    }
    let longest = of_width.iter().rposition(|&n| n > 0).unwrap_or(0);
    let bytes = |n: usize, width: usize| (n * width).div_ceil(8);
    let (mut best, mut fewest) = (longest, bytes(steps.len(), longest));
    let mut long = 0;
    for width in (0..longest).rev() {
        long += of_width[width + 1];
        let size = bytes(steps.len(), width) + 1 + long + bytes(long, longest - width);
        if size < fewest {
            (best, fewest) = (width, size);
        }
    }
    (best as u32, (longest - best) as u32)
}

/// Appends the `width` bits of each value, lowest first.
fn pack(values: impl Iterator<Item = u32>, width: u32, out: &mut Vec<u8>) {
    let (mut pending, mut bits) = (0u64, 0);
    for value in values {
        pending |= u64::from(value) << bits;
        bits += width;
        while bits >= 8 {
            out.push(pending as u8);
            pending >>= 8;
            bits -= 8;
        }
    }
    if bits > 0 {
        out.push(pending as u8);
    }
}

/// Decodes the group at the start of `bytes` into the front of `locations`, one per node in id
/// order, and returns the bitmap of the ids that have a node. [`PADDING`] bytes must follow the
/// group.
pub(crate) fn decode(bytes: &[u8], locations: &mut [Location]) -> u64 {
    let nodes = usize::from(bytes[0]);
    let mut pos = 1;
    let bitmap = if nodes < 8 {
        pos += nodes;
        bytes[1..pos]
            .iter()
            .fold(0, |bits, place| bits | 1 << place)
    } else if nodes < 64 {
        pos += 8;
        word(bytes, 1)
    } else {
        u64::MAX
    };
    let first = word(bytes, pos);
    let mut at = [first as i32, (first >> 32) as i32];
    pos += 8;
    locations[0] = at;
    if nodes > 1 {
        let mut steps = [[0; 64]; 2];
        for steps in &mut steps {
            pos = decode_steps(bytes, pos, &mut steps[..nodes - 1]);
        }
        let steps = steps[0].iter().zip(&steps[1]);
        for (location, (&lon, &lat)) in locations[1..nodes].iter_mut().zip(steps) {
            at = [
                at[0].wrapping_add(unzigzag(lon)),
                at[1].wrapping_add(unzigzag(lat)),
            ];
            *location = at;
        }
    }
    bitmap
}

/// Decodes one axis from `pos` on; returns where it ends.
fn decode_steps(bytes: &[u8], mut pos: usize, steps: &mut [u32]) -> usize {
    let (width, long) = (u32::from(bytes[pos]), usize::from(bytes[pos + 1]));
    pos += 2;
    unpack(&bytes[pos..], width, steps.iter_mut());
    pos += (steps.len() * width as usize).div_ceil(8);
    if long > 0 {
        let high_width = u32::from(bytes[pos]);
        let places = pos + 1;
        pos = places + long;
        let mut high = [0; 64];
        unpack(&bytes[pos..], high_width, high[..long].iter_mut());
        for (&place, high) in bytes[places..pos].iter().zip(high) {
            steps[usize::from(place)] |= high << width;
        }
        pos += (long * high_width as usize).div_ceil(8);
    }
    pos
}

/// Reads one value of `width` bits for each of `values`.
fn unpack<'a>(bytes: &[u8], width: u32, values: impl Iterator<Item = &'a mut u32>) {
    let mut bit = 0;
    for value in values {
        // At most 7 bits before the value and 32 of its own: within one word.
        *value = (word(bytes, bit / 8) >> (bit % 8)) as u32 & low_mask(width);
        bit += width as usize;
    }
}

fn word(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().expect("8 bytes"))
}

/// The lowest `width` bits, up to all 32.
fn low_mask(width: u32) -> u32 {
    ((1u64 << width) - 1) as u32
}

/// What is left of a step above its lowest `width` bits, up to all 32.
fn high_bits(step: u32, width: u32) -> u32 {
    (u64::from(step) >> width) as u32
}

/// Small steps either way become small numbers.
fn zigzag(step: i32) -> u32 {
    ((step << 1) ^ (step >> 31)) as u32
}

fn unzigzag(step: u32) -> i32 {
    (step >> 1) as i32 ^ -((step & 1) as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Encodes a group, checks its size and decodes it again with junk behind it.
    fn roundtrip(nodes: &[(i64, Location)]) -> usize {
        let mut bytes = vec![7; UNIT];
        encode(nodes, &mut bytes);
        let size = bytes.len() - UNIT;
        assert!(size.is_multiple_of(UNIT) && u8::try_from(size / UNIT).is_ok());
        bytes.extend([0xff; PADDING]);
        let mut locations = [[0; 2]; 64];
        let bitmap = decode(&bytes[UNIT..], &mut locations);
        assert_eq!(bitmap.count_ones() as usize, nodes.len());
        for ((id, location), decoded) in nodes.iter().zip(locations) {
            assert_eq!(bitmap >> id.rem_euclid(GROUP) & 1, 1, "node {id}");
            assert_eq!(decoded, *location, "node {id}");
        }
        size
    }

    #[test]
    fn every_count_of_nodes_comes_back() {
        for count in 1..=64 {
            for first in [0, 64 - count, -64] {
                let nodes: Vec<_> = (0..count)
                    .map(|i| (first + i, [i as i32 * 1_003, -(i as i32) * 77]))
                    .collect();
                roundtrip(&nodes);
            }
        }
        // Every other id, so that the bitmap is needed.
        let nodes: Vec<_> = (0..32).map(|i| (i * 2 + 1, [5, i as i32])).collect();
        roundtrip(&nodes);
    }

    #[test]
    fn steps_of_any_length_come_back() {
        let ends = [i32::MIN, -1_800_000_000, -1, 0, 1, 900_000_000, i32::MAX];
        let nodes: Vec<_> = (0..64)
            .map(|i| (i, [ends[i as usize % 7], ends[i as usize * 3 % 7]]))
            .collect();
        roundtrip(&nodes);
        // The longest group there can be: no step fits fewer than 32 bits.
        let step = 1_500_000_000i32;
        let nodes: Vec<_> = (0..64)
            .map(|i| (i, [step, -step].map(|s| s.wrapping_mul(i as i32))))
            .collect();
        assert_eq!(roundtrip(&nodes), 520);
        for bit in 0..32 {
            let nodes = [(3, [0, 0]), (9, [1 << bit, -1 << bit]), (60, [0, 1])];
            roundtrip(&nodes);
        }
    }

    #[test]
    fn a_few_long_steps_do_not_widen_the_others() {
        // A street in Bucharest whose upload took turns with one in Tokyo.
        let near = |i: i64| [261_000_000 + i as i32 * 900, 444_000_000 - i as i32 * 700];
        let far = [1_397_000_000, 356_000_000];
        let street: Vec<_> = (0..64).map(|i| (i, near(i))).collect();
        let mixed: Vec<_> = (0..64)
            .map(|i| (i, if i % 20 == 7 { far } else { near(i) }))
            .collect();
        // Three detours, each two long steps: at most ten bytes more per step.
        assert!(roundtrip(&mixed) <= roundtrip(&street) + 6 * 10);
    }
}
