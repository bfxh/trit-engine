//! Skeleton model and geodesic medial-axis skeleton extraction.
//!
//! The extractor is deterministic and template-free: it starts from the
//! deepest interior voxel, repeatedly adds the voxel farthest from the current
//! tree (weighted by local thickness), connects it back with a shortest path
//! inside the solid domain, contracts degree-2 chains into bones and roots the
//! resulting tree at its highest-degree branch.

use std::collections::BinaryHeap;

use crate::error::RigError;
use crate::mesh::dist_sq;
use crate::voxel::{dijkstra, VoxelGrid};

/// Maximum number of joints supported in one skeleton.
pub const MAX_JOINTS: usize = 32;

/// A joint in a kinematic tree, positioned in integer millimetres.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Joint {
    /// Human-readable joint name (`joint_0`, `joint_1`, ...).
    pub name: String,
    /// World position in millimetres.
    pub position_mm: [i64; 3],
    /// Parent joint index; the root has `None`.
    pub parent: Option<u16>,
}

/// A bone segment connecting a parent joint to a child joint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bone {
    /// Parent joint index.
    pub parent_joint: u16,
    /// Child joint index.
    pub child_joint: u16,
}

/// A rooted kinematic skeleton.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Skeleton {
    /// Joints in canonical order; convention is joint 0 is the root.
    pub joints: Vec<Joint>,
}

impl Skeleton {
    /// Builds and validates a skeleton from joints.
    pub fn new(joints: Vec<Joint>) -> Result<Self, RigError> {
        let skeleton = Self { joints };
        skeleton.validate()?;
        Ok(skeleton)
    }

    /// Number of joints.
    #[must_use]
    pub fn joint_count(&self) -> usize {
        self.joints.len()
    }

    /// Number of bones (joints minus one for a valid tree).
    #[must_use]
    pub fn bone_count(&self) -> usize {
        self.joints
            .iter()
            .filter(|joint| joint.parent.is_some())
            .count()
    }

    /// Returns the root joint index.
    #[must_use]
    pub fn root(&self) -> Option<usize> {
        self.joints.iter().position(|joint| joint.parent.is_none())
    }

    /// Returns bones in joint-index order (every non-root joint with its parent).
    #[must_use]
    pub fn bones(&self) -> Vec<Bone> {
        self.joints
            .iter()
            .enumerate()
            .filter_map(|(index, joint)| {
                joint.parent.map(|parent| Bone {
                    parent_joint: parent,
                    child_joint: index as u16,
                })
            })
            .collect()
    }

    /// Splits the longest bones at their midpoint until the skeleton has at
    /// least `min_joints` joints (capped at [`MAX_JOINTS`] and at the number of
    /// distinct millimetre midpoints available).
    ///
    /// This is intended for simple tube/bar topologies where the medial-axis
    /// extractor contracts to two endpoint joints but a deforming rig needs
    /// intermediate bend joints. Insertion preserves parent-before-child order;
    /// joint names are renumbered `joint_0`, `joint_1`, ... and the result is
    /// validated before returning.
    pub fn subdivide_long_bones(&mut self, min_joints: u16) -> Result<(), RigError> {
        if !(2..=MAX_JOINTS as u16).contains(&min_joints) {
            return Err(RigError::InvalidOption {
                name: "min_joints",
                reason: "must be between 2 and MAX_JOINTS",
            });
        }
        self.validate()?;
        self.reorder_parent_first();
        while self.joints.len() < usize::from(min_joints) {
            let mut best: Option<(f32, usize, usize, [i64; 3])> = None;
            for (child, joint) in self.joints.iter().enumerate() {
                let Some(parent) = joint.parent else {
                    continue;
                };
                let parent = usize::from(parent);
                let bone = Bone {
                    parent_joint: parent as u16,
                    child_joint: child as u16,
                };
                let length = bone_length_mm(self, &bone);
                if length <= 0.0
                    || best.as_ref().is_some_and(|(best_len, best_child, ..)| {
                        length < *best_len || (length == *best_len && child >= *best_child)
                    })
                {
                    continue;
                }
                let a = self.joints[parent].position_mm;
                let b = joint.position_mm;
                let mid = [
                    ((a[0] as f64 + b[0] as f64) * 0.5).round() as i64,
                    ((a[1] as f64 + b[1] as f64) * 0.5).round() as i64,
                    ((a[2] as f64 + b[2] as f64) * 0.5).round() as i64,
                ];
                if mid == a || mid == b {
                    continue;
                }
                best = Some((length, child, parent, mid));
            }
            let Some((_, child, parent, mid)) = best else {
                break;
            };
            // Shift every reference at or after `child`, then insert the new
            // joint immediately before the old child.
            for (index, joint) in self.joints.iter_mut().enumerate() {
                if index == child {
                    continue;
                }
                if let Some(p) = joint.parent {
                    let p = usize::from(p);
                    if p >= child {
                        joint.parent = Some((p + 1) as u16);
                    }
                }
            }
            self.joints.insert(
                child,
                Joint {
                    name: String::new(),
                    position_mm: mid,
                    parent: Some(parent as u16),
                },
            );
            self.joints[child + 1].parent = Some(child as u16);
        }
        for (index, joint) in self.joints.iter_mut().enumerate() {
            joint.name = format!("joint_{index}");
        }
        self.validate()
    }

    /// Reorders joints into breadth-first parent-before-child order.
    fn reorder_parent_first(&mut self) {
        let Some(root) = self.root() else {
            return;
        };
        let count = self.joints.len();
        let mut children = vec![Vec::new(); count];
        for (index, joint) in self.joints.iter().enumerate() {
            if let Some(parent) = joint.parent {
                children[usize::from(parent)].push(index);
            }
        }
        let mut order = Vec::with_capacity(count);
        let mut queue = std::collections::VecDeque::from([root]);
        while let Some(index) = queue.pop_front() {
            order.push(index);
            for &child in &children[index] {
                queue.push_back(child);
            }
        }
        if order.len() != count {
            return;
        }
        let mut remap = vec![u16::MAX; count];
        for (new_index, &old_index) in order.iter().enumerate() {
            remap[old_index] = new_index as u16;
        }
        let old = std::mem::take(&mut self.joints);
        self.joints = order
            .iter()
            .enumerate()
            .map(|(new_index, &old_index)| {
                let mut joint = old[old_index].clone();
                joint.name = format!("joint_{new_index}");
                joint.parent = joint.parent.map(|parent| remap[usize::from(parent)]);
                joint
            })
            .collect();
    }

    /// Validates joint count, parent references, single root and acyclicity.
    pub fn validate(&self) -> Result<(), RigError> {
        let count = self.joints.len();
        if count < 2 {
            return Err(RigError::TooFewJoints { got: count });
        }
        if count > MAX_JOINTS {
            return Err(RigError::TooManyJoints {
                got: count,
                limit: MAX_JOINTS,
            });
        }
        let mut roots = 0usize;
        for (index, joint) in self.joints.iter().enumerate() {
            match joint.parent {
                None => roots += 1,
                Some(parent) if usize::from(parent) >= count || usize::from(parent) == index => {
                    return Err(RigError::InvalidParent {
                        joint: index as u16,
                    });
                }
                Some(_) => {}
            }
        }
        if roots != 1 {
            return Err(RigError::InvalidParent { joint: 0 });
        }
        for start in 0..count {
            let mut cursor = start;
            let mut steps = 0usize;
            while let Some(parent) = self.joints[cursor].parent {
                cursor = usize::from(parent);
                steps += 1;
                if steps > count {
                    return Err(RigError::InvalidParent {
                        joint: start as u16,
                    });
                }
            }
        }
        Ok(())
    }
}

/// Extracts a deterministic skeleton from a voxelized solid domain.
pub(crate) fn extract_skeleton(grid: &VoxelGrid, max_joints: u16) -> Result<Skeleton, RigError> {
    if !(2..=MAX_JOINTS as u16).contains(&max_joints) {
        return Err(RigError::InvalidOption {
            name: "max_joints",
            reason: "must be between 2 and MAX_JOINTS",
        });
    }
    let cells = grid.cell_count();
    let mut depth = vec![0u16; cells];
    let mut boundary_sources = Vec::new();
    for index in 0..cells {
        if !grid.solid[index] {
            continue;
        }
        let [x, y, z] = grid.coords(index);
        let mut on_boundary = false;
        for (dx, dy, dz) in [
            (-1isize, 0isize, 0isize),
            (1, 0, 0),
            (0, -1, 0),
            (0, 1, 0),
            (0, 0, -1),
            (0, 0, 1),
        ] {
            let nx = x as isize + dx;
            let ny = y as isize + dy;
            let nz = z as isize + dz;
            let outside = nx < 0
                || ny < 0
                || nz < 0
                || nx >= grid.dims[0] as isize
                || ny >= grid.dims[1] as isize
                || nz >= grid.dims[2] as isize
                || !grid.solid
                    [(nz as usize * grid.dims[1] + ny as usize) * grid.dims[0] + nx as usize];
            if outside {
                on_boundary = true;
                break;
            }
        }
        if on_boundary {
            boundary_sources.push(index);
        }
    }
    // BFS inward from the boundary to estimate local thickness in voxels.
    let mut queue = std::collections::VecDeque::new();
    for &index in &boundary_sources {
        depth[index] = 1;
        queue.push_back(index);
    }
    while let Some(index) = queue.pop_front() {
        let next_depth = depth[index].saturating_add(1);
        grid.for_each_neighbor(index, |neighbor, _| {
            if depth[neighbor] == 0 {
                depth[neighbor] = next_depth;
                queue.push_back(neighbor);
            }
        });
    }

    let seed = choose_seed(grid, &depth);
    let mut tree = vec![false; cells];
    let mut adjacency: Vec<Vec<u32>> = vec![Vec::new(); cells];
    tree[seed] = true;

    let target_bones = usize::from(max_joints).saturating_sub(1);
    let max_sites = target_bones.clamp(1, 12);
    let mut site_count = 1usize;
    let mut dist_to_tree = dijkstra(grid, &[seed]);
    while site_count < max_sites {
        let mut best: Option<(u32, u32, usize)> = None; // (score, geodesic units, index)
        for (index, &solid) in grid.solid.iter().enumerate() {
            if !solid || tree[index] || dist_to_tree[index] == u32::MAX {
                continue;
            }
            let thickness_bonus = 10u32 + u32::from(depth[index].min(4));
            let score = dist_to_tree[index].saturating_mul(thickness_bonus);
            if best.is_none_or(|(best_score, _, best_index)| {
                score > best_score || (score == best_score && index < best_index)
            }) {
                best = Some((score, dist_to_tree[index], index));
            }
        }
        let Some((_, geodesic_units, target)) = best else {
            break;
        };
        if geodesic_units < 1_500 {
            break;
        }
        let path = shortest_path_to_tree(grid, target, &tree);
        if path.is_empty() {
            break;
        }
        let mut previous = *path.last().expect("non-empty path");
        for &node in path.iter().rev().skip(1) {
            add_tree_edge(&mut tree, &mut adjacency, previous, node);
            previous = node;
        }
        site_count += 1;
        let tree_indices: Vec<usize> = tree
            .iter()
            .enumerate()
            .filter_map(|(index, &value)| value.then_some(index))
            .collect();
        dist_to_tree = dijkstra(grid, &tree_indices);
    }

    let skeleton = contract_tree(grid, &tree, &adjacency)?;
    Ok(prune_to_max_joints(skeleton, usize::from(max_joints)))
}

/// Removes the shortest terminal leaf bones until the skeleton fits
/// `max_joints`, keeping the main limbs and dropping short twigs.
fn prune_to_max_joints(mut skeleton: Skeleton, max_joints: usize) -> Skeleton {
    while skeleton.joints.len() > max_joints && skeleton.joints.len() > 2 {
        let count = skeleton.joints.len();
        let mut children = vec![0usize; count];
        for joint in &skeleton.joints {
            if let Some(parent) = joint.parent {
                children[usize::from(parent)] += 1;
            }
        }
        let mut best: Option<(f32, usize)> = None;
        for (index, joint) in skeleton.joints.iter().enumerate() {
            if joint.parent.is_none() || children[index] != 0 {
                continue;
            }
            let Some(parent) = joint.parent else {
                continue;
            };
            let a = joint.position_mm;
            let b = skeleton.joints[usize::from(parent)].position_mm;
            let dx = (a[0] - b[0]) as f32;
            let dy = (a[1] - b[1]) as f32;
            let dz = (a[2] - b[2]) as f32;
            let length = (dx * dx + dy * dy + dz * dz).sqrt();
            if best.is_none_or(|(best_length, best_index)| {
                length < best_length || (length == best_length && index > best_index)
            }) {
                best = Some((length, index));
            }
        }
        let Some((_, remove)) = best else {
            break;
        };
        skeleton.joints.remove(remove);
        for joint in &mut skeleton.joints {
            if let Some(parent) = joint.parent {
                let parent_usize = usize::from(parent);
                if parent_usize > remove {
                    joint.parent = Some((parent_usize - 1) as u16);
                }
            }
        }
    }
    for (index, joint) in skeleton.joints.iter_mut().enumerate() {
        joint.name = format!("joint_{index}");
    }
    skeleton
}

fn choose_seed(grid: &VoxelGrid, depth: &[u16]) -> usize {
    let mut best_index = 0usize;
    let mut best_depth = 0u16;
    for (index, &solid) in grid.solid.iter().enumerate() {
        if solid && depth[index] > best_depth {
            best_depth = depth[index];
            best_index = index;
        }
    }
    if best_depth > 0 {
        return best_index;
    }
    // Open-surface fallback: use the solid voxel nearest to the centroid.
    let mut centroid = [0f64; 3];
    let mut count = 0usize;
    for (index, &solid) in grid.solid.iter().enumerate() {
        if solid {
            let center = grid.center(index);
            for axis in 0..3 {
                centroid[axis] += f64::from(center[axis]);
            }
            count += 1;
        }
    }
    let centroid = [
        (centroid[0] / count as f64) as f32,
        (centroid[1] / count as f64) as f32,
        (centroid[2] / count as f64) as f32,
    ];
    let mut best_d2 = f32::INFINITY;
    for (index, &solid) in grid.solid.iter().enumerate() {
        if solid {
            let d2 = dist_sq(grid.center(index), centroid);
            if d2 < best_d2 {
                best_d2 = d2;
                best_index = index;
            }
        }
    }
    best_index
}

/// Dijkstra from `target` until every solid voxel is settled, returning the
/// path from `target` to the nearest existing tree voxel (including both ends).
fn shortest_path_to_tree(grid: &VoxelGrid, target: usize, tree: &[bool]) -> Vec<usize> {
    let cells = grid.cell_count();
    let mut dist = vec![u32::MAX; cells];
    let mut prev = vec![u32::MAX; cells];
    let mut heap = BinaryHeap::new();
    dist[target] = 0;
    heap.push((std::cmp::Reverse(0u32), target));
    while let Some((std::cmp::Reverse(cost), index)) = heap.pop() {
        if cost > dist[index] {
            continue;
        }
        grid.for_each_neighbor(index, |neighbor, step| {
            let next = cost.saturating_add(step);
            if next < dist[neighbor] {
                dist[neighbor] = next;
                prev[neighbor] = index as u32;
                heap.push((std::cmp::Reverse(next), neighbor));
            }
        });
    }
    let mut entry: Option<(u32, usize)> = None;
    for (index, &is_tree) in tree.iter().enumerate() {
        if is_tree
            && dist[index] != u32::MAX
            && entry.is_none_or(|(best, best_index)| {
                dist[index] < best || (dist[index] == best && index < best_index)
            })
        {
            entry = Some((dist[index], index));
        }
    }
    let Some((_, mut cursor)) = entry else {
        return Vec::new();
    };
    let mut path = vec![cursor];
    while cursor != target {
        let parent = prev[cursor];
        if parent == u32::MAX {
            return Vec::new();
        }
        cursor = parent as usize;
        path.push(cursor);
    }
    path.reverse(); // tree entry ... target
    path
}

fn add_tree_edge(tree: &mut [bool], adjacency: &mut [Vec<u32>], a: usize, b: usize) {
    tree[a] = true;
    tree[b] = true;
    if a != b {
        if !adjacency[a].contains(&(b as u32)) {
            adjacency[a].push(b as u32);
        }
        if !adjacency[b].contains(&(a as u32)) {
            adjacency[b].push(a as u32);
        }
    }
}

fn contract_tree(
    grid: &VoxelGrid,
    tree: &[bool],
    adjacency: &[Vec<u32>],
) -> Result<Skeleton, RigError> {
    let cells = grid.cell_count();
    let mut critical: Vec<usize> = Vec::new();
    for (index, &is_tree) in tree.iter().enumerate() {
        if is_tree {
            let degree = adjacency[index].len();
            if degree != 2 {
                critical.push(index);
            }
        }
    }
    // A connected tree with at least two nodes always has leaves, so this
    // fallback only triggers for a single-voxel tree.
    if critical.is_empty() {
        let only = tree
            .iter()
            .position(|&value| value)
            .ok_or(RigError::EmptyVoxelDomain)?;
        let mut far = only;
        let mut far_d2 = -1.0f32;
        for (index, &solid) in grid.solid.iter().enumerate() {
            if solid {
                let d2 = dist_sq(grid.center(index), grid.center(only));
                if d2 > far_d2 {
                    far_d2 = d2;
                    far = index;
                }
            }
        }
        if far == only {
            return Err(RigError::EmptyVoxelDomain);
        }
        critical.push(only);
        critical.push(far);
    }
    critical.sort_unstable();
    let mut critical_index = vec![usize::MAX; cells];
    for (slot, &voxel) in critical.iter().enumerate() {
        critical_index[voxel] = slot;
    }
    let joint_slots = critical.len();
    let mut graph: Vec<Vec<usize>> = vec![Vec::new(); joint_slots];
    for (slot, &voxel) in critical.iter().enumerate() {
        for &first in &adjacency[voxel] {
            let first = first as usize;
            let mut previous = voxel;
            let mut cursor = first;
            let mut guard = 0usize;
            while critical_index[cursor] == usize::MAX {
                let next = adjacency[cursor]
                    .iter()
                    .map(|&value| value as usize)
                    .find(|&value| value != previous);
                let Some(next) = next else {
                    break;
                };
                previous = cursor;
                cursor = next;
                guard += 1;
                if guard > cells {
                    return Err(RigError::EmptyVoxelDomain);
                }
            }
            let other = critical_index[cursor];
            if other != usize::MAX
                && other != slot
                && !graph[slot].contains(&other)
                && !graph[other].contains(&slot)
            {
                graph[slot].push(other);
                graph[other].push(slot);
            }
        }
    }
    // Prune isolated slots (possible only for unusual collapsed paths).
    let connected: Vec<bool> = graph
        .iter()
        .map(|neighbors| !neighbors.is_empty())
        .collect();
    if connected.iter().filter(|&&value| value).count() < 2 {
        // Minimal two-joint fallback along the longest axis of the tree.
        let first = critical[0];
        let second = *critical.last().expect("critical non-empty");
        let p0 = quantize(grid.center(first));
        let p1 = quantize(grid.center(second));
        return Skeleton::new(vec![
            Joint {
                name: "joint_0".to_owned(),
                position_mm: p0,
                parent: None,
            },
            Joint {
                name: "joint_1".to_owned(),
                position_mm: p1,
                parent: Some(0),
            },
        ]);
    }
    let root_slot = (0..joint_slots)
        .filter(|&slot| !graph[slot].is_empty())
        .max_by(|&a, &b| {
            graph[a]
                .len()
                .cmp(&graph[b].len())
                .then_with(|| critical[b].cmp(&critical[a]))
        })
        .unwrap_or(0);

    // BFS from root, neighbours ordered by voxel id for a deterministic layout.
    let mut order = Vec::with_capacity(joint_slots);
    let mut old_to_new = vec![usize::MAX; joint_slots];
    let mut parent_new: Vec<Option<u16>> = Vec::new();
    let mut queue = std::collections::VecDeque::new();
    old_to_new[root_slot] = 0;
    parent_new.push(None);
    queue.push_back(root_slot);
    while let Some(slot) = queue.pop_front() {
        order.push(slot);
        let mut neighbors = graph[slot].clone();
        neighbors.sort_unstable_by_key(|&other| critical[other]);
        for other in neighbors {
            if old_to_new[other] == usize::MAX {
                old_to_new[other] = parent_new.len();
                parent_new.push(Some(old_to_new[slot] as u16));
                queue.push_back(other);
            }
        }
    }
    let mut joints = Vec::with_capacity(order.len());
    for (new_index, &slot) in order.iter().enumerate() {
        joints.push(Joint {
            name: format!("joint_{new_index}"),
            position_mm: quantize(grid.center(critical[slot])),
            parent: parent_new[new_index],
        });
    }
    Skeleton::new(joints)
}

fn quantize(position: [f32; 3]) -> [i64; 3] {
    [
        f64::from(position[0]).round() as i64,
        f64::from(position[1]).round() as i64,
        f64::from(position[2]).round() as i64,
    ]
}

/// Length of a bone in millimetres.
#[must_use]
pub fn bone_length_mm(skeleton: &Skeleton, bone: &Bone) -> f32 {
    let a = skeleton.joints[usize::from(bone.parent_joint)].position_mm;
    let b = skeleton.joints[usize::from(bone.child_joint)].position_mm;
    let dx = (a[0] - b[0]) as f32;
    let dy = (a[1] - b[1]) as f32;
    let dz = (a[2] - b[2]) as f32;
    (dx * dx + dy * dy + dz * dz).sqrt()
}
