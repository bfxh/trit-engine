//! Integration tests for `trit-rig`.

use std::collections::HashMap;

use trit_rig::{
    auto_rig, auto_rig_with_min_joints, bone_length_mm, skin_mesh, AutoRigOptions, Joint,
    LocalSkinNet, Mesh, RigError, Skeleton, SkinOptions, WEIGHT_SUM_Q16,
};

type VoxelFace = ([(usize, usize, usize); 4], [isize; 3]);

/// Builds a watertight triangle mesh from a union of occupied grid cells. Each
/// occupied cell emits a quad on every face whose 6-neighbour is empty.
fn voxel_union_mesh(
    dims: [usize; 3],
    cell_mm: f32,
    occupied: &dyn Fn(usize, usize, usize) -> bool,
) -> Mesh {
    let mut vertices: Vec<[f32; 3]> = Vec::new();
    let mut index: HashMap<(usize, usize, usize), u32> = HashMap::new();
    let mut triangles = Vec::new();
    let mut vertex = |corner: (usize, usize, usize), vertices: &mut Vec<[f32; 3]>| -> u32 {
        *index.entry(corner).or_insert_with(|| {
            let id = vertices.len() as u32;
            vertices.push([
                corner.0 as f32 * cell_mm,
                corner.1 as f32 * cell_mm,
                corner.2 as f32 * cell_mm,
            ]);
            id
        })
    };
    let solid = |x: isize, y: isize, z: isize| -> bool {
        x >= 0
            && y >= 0
            && z >= 0
            && (x as usize) < dims[0]
            && (y as usize) < dims[1]
            && (z as usize) < dims[2]
            && occupied(x as usize, y as usize, z as usize)
    };
    for z in 0..dims[2] {
        for y in 0..dims[1] {
            for x in 0..dims[0] {
                if !occupied(x, y, z) {
                    continue;
                }
                let faces: [VoxelFace; 6] = [
                    (
                        [(x, y, z), (x, y + 1, z), (x, y + 1, z + 1), (x, y, z + 1)],
                        [-1, 0, 0],
                    ),
                    (
                        [
                            (x + 1, y, z),
                            (x + 1, y, z + 1),
                            (x + 1, y + 1, z + 1),
                            (x + 1, y + 1, z),
                        ],
                        [1, 0, 0],
                    ),
                    (
                        [(x, y, z), (x, y, z + 1), (x + 1, y, z + 1), (x + 1, y, z)],
                        [0, -1, 0],
                    ),
                    (
                        [
                            (x, y + 1, z),
                            (x + 1, y + 1, z),
                            (x + 1, y + 1, z + 1),
                            (x, y + 1, z + 1),
                        ],
                        [0, 1, 0],
                    ),
                    (
                        [(x, y, z), (x + 1, y, z), (x + 1, y + 1, z), (x, y + 1, z)],
                        [0, 0, -1],
                    ),
                    (
                        [
                            (x, y, z + 1),
                            (x, y + 1, z + 1),
                            (x + 1, y + 1, z + 1),
                            (x + 1, y, z + 1),
                        ],
                        [0, 0, 1],
                    ),
                ];
                for (corners, [dx, dy, dz]) in faces {
                    if solid(x as isize + dx, y as isize + dy, z as isize + dz) {
                        continue;
                    }
                    let ids = [
                        vertex(corners[0], &mut vertices),
                        vertex(corners[1], &mut vertices),
                        vertex(corners[2], &mut vertices),
                        vertex(corners[3], &mut vertices),
                    ];
                    triangles.push([ids[0], ids[1], ids[2]]);
                    triangles.push([ids[0], ids[2], ids[3]]);
                }
            }
        }
    }
    Mesh {
        vertices,
        triangles,
    }
}

/// A T-shaped figure: vertical torso and two horizontal arms, 50 mm cells.
fn t_shape_mesh() -> Mesh {
    voxel_union_mesh([24, 28, 8], 50.0, &|x, y, z| {
        let torso = (9..=14).contains(&x) && (1..=26).contains(&y);
        let arms = (17..=22).contains(&y);
        (torso || arms) && (2..=5).contains(&z)
    })
}

fn plane_mesh() -> Mesh {
    let mut vertices = Vec::new();
    let mut triangles = Vec::new();
    let side = 9u32;
    for z in 0..side {
        for x in 0..side {
            vertices.push([x as f32 * 100.0, 0.0, z as f32 * 100.0]);
        }
    }
    for z in 0..side - 1 {
        for x in 0..side - 1 {
            let a = z * side + x;
            let b = a + 1;
            let c = a + side;
            let d = c + 1;
            triangles.push([a, b, c]);
            triangles.push([b, d, c]);
        }
    }
    Mesh {
        vertices,
        triangles,
    }
}

fn weight_vector(weights: &[trit_rig::VertexWeights], vertex: usize, bones: usize) -> Vec<f32> {
    let mut row = vec![0.0f32; bones];
    for influence in weights[vertex].iter() {
        row[influence.bone as usize] = f32::from(influence.weight_q16) / 65_535.0;
    }
    row
}

#[test]
fn cube_auto_rig_produces_tree_and_normalized_weights() {
    let mesh = Mesh::box_mesh([-150.0, -150.0, -150.0], [150.0, 150.0, 150.0]);
    let mut options = AutoRigOptions {
        voxel_resolution: 16,
        max_joints: 4,
        ..AutoRigOptions::default()
    };
    options.skin.use_neural = false;
    let result = auto_rig(&mesh, &options).expect("cube rig should succeed");
    assert!(result.skeleton.joint_count() >= 2);
    assert!(result.skeleton.joint_count() <= 4);
    assert_eq!(result.report.joints, result.skeleton.joint_count());
    assert_eq!(result.report.bones, result.skeleton.bone_count());
    assert!(result.report.surface_voxels > 0);
    assert!(result.report.solid_voxels >= result.report.surface_voxels);
    assert_eq!(result.weights.vertices.len(), mesh.vertices.len());
    assert_eq!(result.weights.bone_count, result.skeleton.bone_count());
    for weights in &result.weights.vertices {
        assert!((1..=4).contains(&weights.count));
        assert_eq!(weights.total_q16(), WEIGHT_SUM_Q16);
    }
    for bone in result.skeleton.bones() {
        assert!(bone_length_mm(&result.skeleton, &bone) > 0.0);
    }
}

#[test]
fn t_shape_extracts_branching_skeleton() {
    let mesh = t_shape_mesh();
    let options = AutoRigOptions {
        voxel_resolution: 24,
        max_joints: 10,
        skin: SkinOptions {
            use_neural: false,
            ..SkinOptions::default()
        },
    };
    let result = auto_rig(&mesh, &options).expect("T-shape rig should succeed");
    assert!(
        result.skeleton.joint_count() >= 4,
        "expected at least 4 joints on a T shape, got {}",
        result.skeleton.joint_count()
    );
    assert!(result.report.interior_voxels > 0, "T mesh is watertight");
    let mut children = vec![0usize; result.skeleton.joint_count()];
    for joint in &result.skeleton.joints {
        if let Some(parent) = joint.parent {
            children[parent as usize] += 1;
        }
    }
    assert!(
        children.iter().any(|&count| count >= 2),
        "expected a branching joint, children: {children:?}"
    );
}

#[test]
fn weights_separate_limbs_and_stay_smooth() {
    let mesh = t_shape_mesh();
    let options = AutoRigOptions {
        voxel_resolution: 24,
        max_joints: 10,
        skin: SkinOptions {
            use_neural: false,
            ..SkinOptions::default()
        },
    };
    let result = auto_rig(&mesh, &options).expect("T-shape rig should succeed");
    let bones = result.skeleton.bone_count();
    let mut left = 0usize;
    let mut right = 0usize;
    for (index, vertex) in mesh.vertices.iter().enumerate() {
        if vertex[0] < mesh.vertices[left][0] {
            left = index;
        }
        if vertex[0] > mesh.vertices[right][0] {
            right = index;
        }
    }
    let left_weights = weight_vector(&result.weights.vertices, left, bones);
    let right_weights = weight_vector(&result.weights.vertices, right, bones);
    let dot: f32 = left_weights
        .iter()
        .zip(right_weights.iter())
        .map(|(a, b)| a * b)
        .sum();
    assert!(
        dot < 0.2,
        "left/right arm tips should be driven by different bones, dot={dot}"
    );

    let mut edge_l1_sum = 0.0f32;
    let edges = mesh.edges();
    for &(a, b) in &edges {
        let wa = weight_vector(&result.weights.vertices, a as usize, bones);
        let wb = weight_vector(&result.weights.vertices, b as usize, bones);
        let l1: f32 = wa.iter().zip(wb.iter()).map(|(x, y)| (x - y).abs()).sum();
        edge_l1_sum += l1;
    }
    let mean_edge_l1 = edge_l1_sum / edges.len() as f32;
    assert!(
        mean_edge_l1 < 0.6,
        "skin weights should be smooth across mesh edges, mean L1={mean_edge_l1}"
    );
}

#[test]
fn neural_refiner_reduces_loss_and_is_deterministic() {
    let mesh = t_shape_mesh();
    let options = AutoRigOptions {
        voxel_resolution: 22,
        max_joints: 8,
        skin: SkinOptions {
            use_neural: true,
            neural_epochs: 18,
            neural_hidden: 8,
            neural_lr: 0.08,
            ..SkinOptions::default()
        },
    };
    let first = auto_rig(&mesh, &options).expect("neural rig should succeed");
    let second = auto_rig(&mesh, &options).expect("neural rig should succeed twice");
    assert!(first.report.skin.neural_used);
    assert_eq!(first.report.skin.neural_epochs, 18);
    assert!(first.report.skin.loss_before > 0.0);
    assert!(
        first.report.skin.loss_after < first.report.skin.loss_before * 0.85,
        "expected local neural training to reduce distillation loss: before={} after={}",
        first.report.skin.loss_before,
        first.report.skin.loss_after
    );
    assert_eq!(first, second, "local neural training must be deterministic");
    for weights in &first.weights.vertices {
        assert_eq!(weights.total_q16(), WEIGHT_SUM_Q16);
    }
}

#[test]
fn neural_network_toy_training_reduces_loss() {
    let inputs: Vec<Vec<f32>> = (0..32)
        .map(|index| {
            let t = index as f32 / 31.0;
            vec![t, (t * 3.1).sin(), (t * 2.0 - 1.0).abs()]
        })
        .collect();
    let targets: Vec<Vec<f32>> = inputs
        .iter()
        .map(|input| {
            if input[0] < 0.5 {
                vec![0.9, 0.05, 0.05]
            } else {
                vec![0.05, 0.9, 0.05]
            }
        })
        .collect();
    let mut net = LocalSkinNet::new(3, 8, 3, 42).expect("valid network");
    let (before, after) = net.train(&inputs, &targets, 80, 0.2);
    assert!(
        after < before * 0.5,
        "toy neural training should fit the targets: before={before} after={after}"
    );
}

#[test]
fn open_surface_mesh_falls_back_to_surface_domain() {
    let mesh = plane_mesh();
    let options = AutoRigOptions {
        voxel_resolution: 16,
        max_joints: 6,
        skin: SkinOptions {
            use_neural: false,
            smooth_iterations: 1,
            ..SkinOptions::default()
        },
    };
    let result = auto_rig(&mesh, &options).expect("open surface must still rig");
    assert_eq!(result.report.interior_voxels, 0);
    assert!(result.report.surface_voxels > 0);
    assert!(result.skeleton.joint_count() >= 2);
    assert_eq!(result.weights.vertices.len(), mesh.vertices.len());
    for weights in &result.weights.vertices {
        assert_eq!(weights.total_q16(), WEIGHT_SUM_Q16);
    }
}

#[test]
fn custom_skeleton_skin_limits_to_four_influences() {
    let mut joints = Vec::new();
    for index in 0..6u16 {
        joints.push(Joint {
            name: format!("j{index}"),
            position_mm: [i64::from(index) * 100, 0, 0],
            parent: if index > 0 { Some(index - 1) } else { None },
        });
    }
    let skeleton = Skeleton::new(joints).expect("valid chain");
    assert_eq!(skeleton.bone_count(), 5);
    let mesh = Mesh::box_mesh([-40.0, -180.0, -80.0], [540.0, 180.0, 80.0]);
    let options = SkinOptions {
        voxel_resolution: 16,
        smooth_iterations: 1,
        use_neural: false,
        ..SkinOptions::default()
    };
    let weights = skin_mesh(&mesh, &skeleton, &options).expect("skin should succeed");
    assert_eq!(weights.bone_count, 5);
    assert!(weights.report.max_influences_used <= 4);
    assert!(weights.vertices.iter().all(|w| (1..=4).contains(&w.count)));
    assert!(weights
        .vertices
        .iter()
        .all(|w| w.total_q16() == WEIGHT_SUM_Q16));
    assert!(
        weights.vertices.iter().any(|w| w.count >= 2),
        "vertices near the middle of the chain should blend multiple bones"
    );
}

#[test]
fn degenerate_mesh_and_option_errors_are_reported() {
    let empty = Mesh::default();
    assert_eq!(
        auto_rig(&empty, &AutoRigOptions::default()).unwrap_err(),
        RigError::EmptyMesh
    );

    let no_triangles = Mesh {
        vertices: vec![[0.0; 3]],
        triangles: Vec::new(),
    };
    assert_eq!(
        auto_rig(&no_triangles, &AutoRigOptions::default()).unwrap_err(),
        RigError::NoTriangles
    );

    let mut bad_triangle = Mesh::box_mesh([0.0; 3], [10.0; 3]);
    bad_triangle.triangles[0][0] = 99;
    assert_eq!(
        auto_rig(&bad_triangle, &AutoRigOptions::default()).unwrap_err(),
        RigError::InvalidTriangle {
            triangle: 0,
            vertex: 99
        }
    );

    let mesh = Mesh::box_mesh([-50.0; 3], [50.0; 3]);
    let bad_resolution = AutoRigOptions {
        voxel_resolution: 2,
        ..AutoRigOptions::default()
    };
    assert!(matches!(
        auto_rig(&mesh, &bad_resolution).unwrap_err(),
        RigError::VoxelResolution { .. }
    ));
    let mut options = AutoRigOptions {
        voxel_resolution: 16,
        max_joints: 1,
        ..AutoRigOptions::default()
    };
    assert!(matches!(
        auto_rig(&mesh, &options).unwrap_err(),
        RigError::InvalidOption {
            name: "max_joints",
            ..
        }
    ));
    options.max_joints = 4;
    options.skin.smooth_iterations = 9;
    assert!(matches!(
        auto_rig(&mesh, &options).unwrap_err(),
        RigError::InvalidOption {
            name: "smooth_iterations",
            ..
        }
    ));
}

#[test]
fn skeleton_rejects_cycles_and_two_roots() {
    let cycle = Skeleton {
        joints: vec![
            Joint {
                name: "a".to_owned(),
                position_mm: [0, 0, 0],
                parent: Some(1),
            },
            Joint {
                name: "b".to_owned(),
                position_mm: [100, 0, 0],
                parent: Some(0),
            },
        ],
    };
    assert!(matches!(
        cycle.validate().unwrap_err(),
        RigError::InvalidParent { .. }
    ));
    let two_roots = Skeleton {
        joints: vec![
            Joint {
                name: "a".to_owned(),
                position_mm: [0, 0, 0],
                parent: None,
            },
            Joint {
                name: "b".to_owned(),
                position_mm: [100, 0, 0],
                parent: None,
            },
        ],
    };
    assert!(matches!(
        two_roots.validate().unwrap_err(),
        RigError::InvalidParent { .. }
    ));
}

#[test]
fn straight_chain_subdivides_to_requested_bend_joints() {
    let mut skeleton = Skeleton {
        joints: vec![
            Joint {
                name: "a".to_owned(),
                position_mm: [0, 0, 0],
                parent: None,
            },
            Joint {
                name: "b".to_owned(),
                position_mm: [800, 0, 0],
                parent: Some(0),
            },
        ],
    };
    skeleton.subdivide_long_bones(4).expect("subdivide");
    assert_eq!(skeleton.joint_count(), 4);
    assert_eq!(skeleton.bone_count(), 3);
    let xs: Vec<i64> = skeleton.joints.iter().map(|j| j.position_mm[0]).collect();
    assert_eq!(xs, vec![0, 200, 400, 800]);
    for (index, joint) in skeleton.joints.iter().enumerate() {
        assert_eq!(joint.name, format!("joint_{index}"));
        if index > 0 {
            assert!(usize::from(joint.parent.unwrap()) < index);
        }
    }

    // End-to-end: a long thin bar must still receive at least the requested
    // four joints after extraction, then skin against the subdivided skeleton.
    let mesh = Mesh::box_mesh([0.0, 0.0, 0.0], [20.0, 20.0, 800.0]);
    let options = AutoRigOptions {
        voxel_resolution: 16,
        max_joints: 4,
        skin: SkinOptions {
            use_neural: false,
            smooth_iterations: 1,
            ..SkinOptions::default()
        },
    };
    let result = auto_rig_with_min_joints(&mesh, &options, 4).expect("bar rig");
    assert_eq!(result.skeleton.joint_count(), 4);
    assert_eq!(result.report.joints, 4);
    assert_eq!(result.weights.vertices.len(), mesh.vertices.len());
    assert!(result
        .weights
        .vertices
        .iter()
        .all(|w| w.total_q16() == WEIGHT_SUM_Q16));
    assert!(matches!(
        auto_rig_with_min_joints(&mesh, &options, 5).unwrap_err(),
        RigError::InvalidOption {
            name: "min_joints",
            ..
        }
    ));
}
