//! The number of each node in the graph, which comes from the app's id.
//!
//! The graph adds up the wires into one input, and merges the events of several, in the order of
//! the numbers. So two sessions with the same patch sound the same, whatever they played before.
//!
//! The same program gets the same numbers each time it runs. Another program, or another build of
//! it, may not: the standard library may write a type into its hasher another way from one release
//! to the next, and it writes arrays and `Vec`s of numbers in the byte order of the machine.

use std::hash::{Hash, Hasher};

use tutti_graph::NodeKey;

/// Set in the number of each node of a patch. The session's own nodes have numbers without it.
const PATCH_NODE_BIT: u64 = 1 << 63;

/// Returns the number of the node with the id `id`. It is even: the number after it is for the
/// second part of a node that is two in the graph.
pub(crate) fn find_node_key(id: &impl Hash) -> NodeKey {
    let mut hasher = IdHasher(0xcbf2_9ce4_8422_2325);
    id.hash(&mut hasher);
    NodeKey::new(PATCH_NODE_BIT | (hasher.finish() & !(PATCH_NODE_BIT | 1)))
}

/// Returns whether `key` is the number of a node of a patch, and not of one of the session's own.
pub(crate) const fn is_patch_node(key: NodeKey) -> bool {
    key.get() & PATCH_NODE_BIT != 0
}

/// Returns the number of the second part of the node whose first part has `key`.
pub(crate) const fn second_part_key(key: NodeKey) -> NodeKey {
    NodeKey::new(key.get() | 1)
}

/// FNV-1a, and then the last step of `SplitMix64`, which spreads ids that differ in a few bits
/// over all of them. The standard hashers promise no number from one release to the next, so this
/// one is written here. A single integer goes in as little-endian, and a `usize` as 64 bits.
struct IdHasher(u64);

impl Hasher for IdHasher {
    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 = (self.0 ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }

    fn write_u16(&mut self, number: u16) {
        self.write(&number.to_le_bytes());
    }

    fn write_u32(&mut self, number: u32) {
        self.write(&number.to_le_bytes());
    }

    fn write_u64(&mut self, number: u64) {
        self.write(&number.to_le_bytes());
    }

    fn write_u128(&mut self, number: u128) {
        self.write(&number.to_le_bytes());
    }

    fn write_usize(&mut self, number: usize) {
        self.write_u64(number as u64);
    }

    fn write_isize(&mut self, number: isize) {
        self.write_u64(number as i64 as u64);
    }

    fn finish(&self) -> u64 {
        let mut number = self.0;
        number = (number ^ (number >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        number = (number ^ (number >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        number ^ (number >> 31)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The hasher stays as it is: another one would move the order of sums, and what a node's
    /// `prepare` sees, in every program that uses the session.
    #[test]
    fn the_numbers_of_ids_do_not_change() {
        let keys = [
            find_node_key(&1_u32),
            find_node_key(&2_u32),
            find_node_key(&"a"),
            find_node_key(&1_usize),
        ];
        let expected = [
            16_040_831_228_450_459_584,
            18_127_135_579_450_868_280,
            11_042_562_543_897_243_060,
            15_899_602_018_015_662_932,
        ];
        assert_eq!(keys.map(NodeKey::get), expected);
        assert_eq!(find_node_key(&1_usize), find_node_key(&1_u64));
    }
}
