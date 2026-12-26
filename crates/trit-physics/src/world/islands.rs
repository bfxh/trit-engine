//! Union-find islands: bodies connected by dynamic-dynamic contacts and
//! joints, used by the sleeping/waking passes.

use super::*;

/// Root of `index` in the union-find forest `parent`.
fn island_root(parent: &mut [usize], mut index: usize) -> usize {
    while parent[index] != index {
        parent[index] = parent[parent[index]];
        index = parent[index];
    }
    index
}

fn island_union(parent: &mut [usize], a: usize, b: usize) {
    let root_a = island_root(parent, a);
    let root_b = island_root(parent, b);
    if root_a != root_b {
        parent[root_b] = root_a;
    }
}

/// Groups bodies into islands connected by `pairs` (dynamic-dynamic contacts)
/// and joints. Returns the root index of each body; fixed bodies are nodes
/// but never bridge two dynamic bodies because only dynamic-dynamic pairs
/// are unioned.
pub(super) fn island_roots(count: usize, joints: &[Joint], pairs: &[(usize, usize)]) -> Vec<usize> {
    let mut parent: Vec<usize> = (0..count).collect();
    for &(a, b) in pairs {
        island_union(&mut parent, a, b);
    }
    for joint in joints {
        island_union(&mut parent, joint.a.index(), joint.b.index());
    }
    (0..count)
        .map(|index| island_root(&mut parent, index))
        .collect()
}
