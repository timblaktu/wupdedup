//! A BK-tree for Hamming-radius search over 64-bit perceptual hashes.
//!
//! Copied from czkawka (<https://github.com/qarmin/czkawka>, commit 76b4c3e,
//! `czkawka_core/src/common/bk_tree/mod.rs`), MIT License, Copyright (c)
//! 2020-2026 Rafał Mikrut; czkawka's version is itself based on bk-tree
//! 0.5.0 by Eugene Bulkin (MIT), <https://github.com/eugene-bulkin/rust-bk-tree>.
//! See NOTICE in the repository root for the license text.
//!
//! Changes from czkawka: keys are `u64` hashes with a fixed Hamming metric
//! (no `Metric` trait, no `Borrow` lookups), `find` collects into a
//! sorted `Vec` instead of returning an iterator, and `find_exact`,
//! `Extend` and the `Debug` impl were dropped.

use super::phash::distance;

struct BKNode {
    key: u64,
    /// Pairs of (distance from this node, node index), sorted by distance.
    children: Vec<(u32, u32)>,
}

impl BKNode {
    fn max_child_distance(&self) -> u32 {
        self.children.last().map_or(0, |(distance, _)| *distance)
    }
}

/// A [BK-tree](https://en.wikipedia.org/wiki/BK-tree) stored in a single
/// arena; the first node is the root.
#[derive(Default)]
pub struct BKTree {
    nodes: Vec<BKNode>,
}

impl BKTree {
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of distinct keys.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Adds a key to the tree. A key equal to an already present one is
    /// ignored.
    pub fn add(&mut self, key: u64) {
        let Some(root) = self.nodes.first() else {
            self.nodes.push(BKNode {
                key,
                children: Vec::new(),
            });
            return;
        };
        let mut current_index = 0;
        let mut current_distance = distance(root.key, key);
        while current_distance > 0 {
            let Some(current) = self.nodes.get(current_index) else {
                return;
            };
            match current
                .children
                .binary_search_by_key(&current_distance, |(distance, _)| *distance)
            {
                Ok(position) => {
                    current_index = current
                        .children
                        .get(position)
                        .map_or(0, |(_, index)| *index as usize);
                    let Some(next) = self.nodes.get(current_index) else {
                        return;
                    };
                    current_distance = distance(next.key, key);
                }
                Err(position) => {
                    let new_index = u32::try_from(self.nodes.len())
                        .expect("BK-tree cannot hold more than u32::MAX nodes");
                    self.nodes.push(BKNode {
                        key,
                        children: Vec::new(),
                    });
                    if let Some(parent) = self.nodes.get_mut(current_index) {
                        parent
                            .children
                            .insert(position, (current_distance, new_index));
                    }
                    return;
                }
            }
        }
    }

    /// All keys within `tolerance` of `key`, as `(distance, key)` pairs
    /// sorted by distance, then key.
    pub fn find(&self, key: u64, tolerance: u32) -> Vec<(u32, u64)> {
        let mut found = Vec::new();
        let mut candidates: Vec<u32> = if self.nodes.is_empty() {
            Vec::new()
        } else {
            vec![0]
        };
        while let Some(candidate) = candidates.pop() {
            let Some(current) = self.nodes.get(candidate as usize) else {
                continue;
            };
            let distance = distance(key, current.key);
            // czkawka's threshold_distance: skip nodes whose subtree cannot
            // hold a match.
            if distance > current.max_child_distance().saturating_add(tolerance) {
                continue;
            }
            let min_distance = distance.saturating_sub(tolerance);
            let max_distance = distance.saturating_add(tolerance);
            let first = current
                .children
                .partition_point(|(child_distance, _)| *child_distance < min_distance);
            let last = current
                .children
                .partition_point(|(child_distance, _)| *child_distance <= max_distance);
            if let Some(matching_children) = current.children.get(first..last) {
                candidates.extend(matching_children.iter().map(|(_, index)| *index));
            }
            if distance <= tolerance {
                found.push((distance, current.key));
            }
        }
        found.sort_unstable();
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn brute_force(keys: &[u64], query: u64, tolerance: u32) -> Vec<(u32, u64)> {
        let mut out: Vec<(u32, u64)> = keys
            .iter()
            .map(|&k| (distance(query, k), k))
            .filter(|(d, _)| *d <= tolerance)
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    #[test]
    fn test_find_matches_brute_force() {
        // Deterministic pseudo-random keys, plus near neighbours of some.
        let mut keys = Vec::new();
        let mut x: u64 = 0x1234_5678;
        for i in 0..400 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            keys.push(x);
            if i % 5 == 0 {
                keys.push(x ^ (1 << (i % 64)));
                keys.push(x ^ (0b1011 << (i % 60)));
            }
        }
        keys.push(keys[0]); // a duplicate key is stored once
        let mut tree = BKTree::new();
        for &k in &keys {
            tree.add(k);
        }
        let distinct: std::collections::BTreeSet<u64> = keys.iter().copied().collect();
        assert_eq!(tree.len(), distinct.len());
        for (i, &q) in keys.iter().enumerate().step_by(7) {
            for tolerance in [0, 1, 3, 8, 20] {
                assert_eq!(
                    tree.find(q, tolerance),
                    brute_force(&keys, q, tolerance),
                    "query {i} tolerance {tolerance}"
                );
            }
        }
        assert!(BKTree::new().find(1, 64).is_empty());
    }
}
