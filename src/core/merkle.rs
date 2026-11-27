//! Merkle trees (odd leaf counts duplicate the last leaf).

use crate::core::hash::{Hash, ZERO, hash_pair};

pub fn merkle_root(leaves: &[Hash]) -> Hash {
    if leaves.is_empty() {
        return ZERO;
    }
    let mut layer = leaves.to_vec();
    while layer.len() > 1 {
        if layer.len() % 2 == 1 {
            layer.push(*layer.last().expect("non-empty layer"));
        }
        layer = layer
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| hash_pair(&pair[0], &pair[1]))
            .collect();
    }
    layer[0]
}

/// Authentication path from leaf `index` up to the root of `leaves`.
pub fn merkle_path(leaves: &[Hash], index: usize) -> Vec<Hash> {
    if leaves.is_empty() || index >= leaves.len() {
        return Vec::new();
    }
    let mut path = Vec::new();
    let mut layer = leaves.to_vec();
    let mut idx = index;
    while layer.len() > 1 {
        if layer.len() % 2 == 1 {
            layer.push(*layer.last().expect("non-empty layer"));
        }
        let sibling = if idx % 2 == 0 { idx + 1 } else { idx - 1 };
        path.push(layer[sibling]);
        layer = layer
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| hash_pair(&pair[0], &pair[1]))
            .collect();
        idx /= 2;
    }
    path
}

/// Recompute a root from a leaf and its authentication path.
pub fn root_from_path(mut leaf: Hash, path: &[Hash], mut index: usize) -> Hash {
    for sibling in path {
        leaf = if index % 2 == 0 {
            hash_pair(&leaf, sibling)
        } else {
            hash_pair(sibling, &leaf)
        };
        index /= 2;
    }
    leaf
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leaf(n: u8) -> Hash {
        let mut h = ZERO;
        h[31] = n;
        h
    }

    #[test]
    fn root_and_path_agree() {
        let leaves: Vec<Hash> = (1..=7).map(leaf).collect();
        let root = merkle_root(&leaves);
        for (i, leaf_hash) in leaves.iter().enumerate() {
            let path = merkle_path(&leaves, i);
            assert_eq!(root_from_path(*leaf_hash, &path, i), root);
        }
    }

    #[test]
    fn empty_tree_is_zero() {
        assert_eq!(merkle_root(&[]), ZERO);
    }
}
