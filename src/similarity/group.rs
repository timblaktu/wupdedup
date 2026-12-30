//! Grouping of perceptual hashes within a Hamming threshold.
//!
//! Ported from czkawka (<https://github.com/qarmin/czkawka>, commit 76b4c3e,
//! `czkawka_core/src/tools/similar_images/core.rs`:
//! `compare_hashes_with_non_zero_tolerance`, `connect_results_simplified`,
//! `collect_hash_compare_result`, `find_similar_hashes`), MIT License,
//! Copyright (c) 2020-2026 Rafał Mikrut. See NOTICE in the repository root
//! for the license text.
//!
//! The idea (czkawka's "parent assignment"): every hash is looked up in a
//! BK-tree; each hash within the threshold becomes the child of the most
//! similar hash that found it, and a hash that is already a parent never
//! becomes a child. Groups are a parent and its direct children, so every
//! member is within the threshold of its group's parent and groups do not
//! chain (A~B, B~C does not put A and C in one group unless both are near
//! the parent). Hashes shared by several contents always lead a group.
//!
//! Changes from czkawka: `u64` hashes and `BTreeMap`/`BTreeSet` instead of
//! byte-vector hashes and `IndexMap`/`IndexSet`, a sequential search in
//! sorted hash order (czkawka searches each chunk of 1000 in parallel
//! against the state at the chunk's start; this does the same, one hash
//! after another), so the result is deterministic; no reference folders,
//! no progress or stop flag; the parent counters saturate instead of
//! panicking. `merge_overlapping_groups` is not needed: each content has
//! exactly one hash here (no geometric-invariance hashes), so groups of
//! hashes never share a file.

use std::collections::{BTreeMap, BTreeSet};

use super::bktree::BKTree;

/// Hashes looked up per round (czkawka's chunk size): matches found in one
/// round are connected before the next round searches.
const CHUNK: usize = 1000;

/// One group: a parent hash and its children with their distance to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HashGroup {
    pub parent: u64,
    /// Sorted by distance, then hash.
    pub children: Vec<(u64, u32)>,
}

impl HashGroup {
    /// The parent (distance 0) and the children.
    pub fn members(&self) -> impl Iterator<Item = (u64, u32)> + '_ {
        std::iter::once((self.parent, 0)).chain(self.children.iter().copied())
    }
}

/// Group `hashes` (hash -> number of different contents with that hash)
/// within `tolerance` bits. A group has at least two contents: a parent
/// with children, or a hash shared by several contents. Groups are sorted
/// by parent hash.
pub fn group_hashes(hashes: &BTreeMap<u64, usize>, tolerance: u32) -> Vec<HashGroup> {
    let multiple: BTreeSet<u64> = hashes
        .iter()
        .filter(|(_, n)| **n >= 2)
        .map(|(h, _)| *h)
        .collect();
    if tolerance == 0 {
        return multiple
            .into_iter()
            .map(|parent| HashGroup {
                parent,
                children: Vec::new(),
            })
            .collect();
    }

    let mut tree = BKTree::new();
    for &h in hashes.keys() {
        tree.add(h);
    }
    // Hash -> number of children.
    let mut parents: BTreeMap<u64, u32> = BTreeMap::new();
    // Child -> (parent, distance).
    let mut similarity: BTreeMap<u64, (u64, u32)> = BTreeMap::new();

    let base: Vec<u64> = hashes.keys().copied().collect();
    for chunk in base.chunks(CHUNK) {
        let partial: Vec<(u64, Vec<(u32, u64)>)> = chunk
            .iter()
            .map(|&hash| {
                let found: Vec<(u32, u64)> = tree
                    .find(hash, tolerance)
                    .into_iter()
                    .filter(|(d, other)| {
                        *d != 0 && !parents.contains_key(other) && !multiple.contains(other)
                    })
                    // Already closer to its own parent: cannot move here.
                    .filter(|(d, other)| similarity.get(other).is_none_or(|(_, o)| d < o))
                    .collect();
                (hash, found)
            })
            .filter(|(hash, found)| !found.is_empty() || multiple.contains(hash))
            .collect();
        connect(partial, &mut parents, &mut similarity, &multiple);
    }
    for &h in &multiple {
        parents.entry(h).or_insert(0);
    }

    let mut groups: BTreeMap<u64, Vec<(u64, u32)>> = parents
        .into_iter()
        .filter(|(h, children)| *children > 0 || multiple.contains(h))
        .map(|(h, _)| (h, Vec::new()))
        .collect();
    for (child, (parent, d)) in similarity {
        if let Some(children) = groups.get_mut(&parent) {
            children.push((child, d));
        }
    }
    groups
        .into_iter()
        .map(|(parent, mut children)| {
            children.sort_unstable_by_key(|&(h, d)| (d, h));
            HashGroup { parent, children }
        })
        .collect()
}

/// czkawka's `connect_results_simplified`: turn the matches of one round
/// into parent/child links, most similar pairs first.
fn connect(
    partial: Vec<(u64, Vec<(u32, u64)>)>,
    parents: &mut BTreeMap<u64, u32>,
    similarity: &mut BTreeMap<u64, (u64, u32)>,
    multiple: &BTreeSet<u64>,
) {
    let mut flat: Vec<(u64, u32, u64)> = partial
        .into_iter()
        .flat_map(|(original, found)| found.into_iter().map(move |(d, c)| (original, d, c)))
        .collect();
    // Stable: equal distances keep the search order.
    flat.sort_by_key(|&(_, d, _)| d);

    for (original, d, compared) in flat {
        // A parent is never re-parented (czkawka: too complex to track).
        if parents.contains_key(&compared) {
            continue;
        }
        let compared_parent = match similarity.get(&compared) {
            Some(&(other_parent, other_d)) if other_d > d => Some(other_parent),
            Some(_) => continue,
            None => None,
        };

        if let Some(&(current_parent, current_d)) = similarity.get(&original) {
            // `original` is a child already: it becomes a parent only when
            // this pair is closer than its current link.
            if current_d <= d {
                continue;
            }
            if let Some(count) = parents.get_mut(&current_parent) {
                *count = count.saturating_sub(1);
                if *count == 0 && !multiple.contains(&current_parent) {
                    parents.remove(&current_parent);
                }
            }
            similarity.remove(&original);
            parents.insert(original, 1);
        } else {
            *parents.entry(original).or_insert(0) += 1;
        }

        similarity.insert(compared, (original, d));
        if let Some(p) = compared_parent
            && let Some(count) = parents.get_mut(&p)
        {
            *count = count.saturating_sub(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counts(hashes: &[(u64, usize)]) -> BTreeMap<u64, usize> {
        hashes.iter().copied().collect()
    }

    #[test]
    fn test_near_hashes_group_far_ones_do_not() {
        let a = 0xF0F0_F0F0_F0F0_F0F0u64;
        let groups = group_hashes(
            &counts(&[
                (a, 1),
                (a ^ 0b1, 1),   // 1 bit from a
                (a ^ 0b111, 1), // 3 bits from a
                (!a, 1),        // 64 bits away
                (0x0123_4567_89AB_CDEF, 1),
            ]),
            4,
        );
        assert_eq!(
            groups,
            vec![HashGroup {
                parent: a,
                children: vec![(a ^ 0b1, 1), (a ^ 0b111, 3)],
            }]
        );
    }

    #[test]
    fn test_shared_hash_is_a_group_alone_and_at_zero_tolerance() {
        let h = 42u64;
        let only = counts(&[(h, 2), (h ^ (0xFF << 8), 1)]);
        let expected = vec![HashGroup {
            parent: h,
            children: Vec::new(),
        }];
        assert_eq!(group_hashes(&only, 0), expected);
        assert_eq!(group_hashes(&only, 3), expected);
        assert!(group_hashes(&counts(&[(1, 1), (3, 1)]), 0).is_empty());
    }

    /// Groups do not chain: a ~ b and b ~ c within the threshold, a and c
    /// apart, gives no group holding a and c with c beyond the threshold
    /// of its parent.
    #[test]
    fn test_no_chaining_beyond_the_threshold() {
        let a = 0u64;
        let b = 0b1111u64; // 4 from a
        let c = 0b1111_1111u64; // 4 from b, 8 from a
        let groups = group_hashes(&counts(&[(a, 1), (b, 1), (c, 1)]), 4);
        for g in &groups {
            for (h, d) in g.members() {
                assert_eq!(super::super::phash::distance(g.parent, h), d);
                assert!(d <= 4, "{groups:?}");
            }
        }
        let grouped: usize = groups.iter().map(|g| g.children.len() + 1).sum();
        assert!(grouped >= 2, "{groups:?}");
    }

    #[test]
    fn test_deterministic() {
        let mut hashes = BTreeMap::new();
        let mut x = 7u64;
        for _ in 0..300 {
            x = x
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            hashes.insert(x, 1);
            hashes.insert(x ^ 0b101, 1);
        }
        assert_eq!(group_hashes(&hashes, 6), group_hashes(&hashes, 6));
        assert!(group_hashes(&hashes, 6).len() >= 300);
    }
}
