use std::collections::HashMap;
use trit_rig::{auto_rig, AutoRigOptions, Mesh, SkinOptions};

type VoxelFace = ([(usize, usize, usize); 4], [isize; 3]);

fn voxel_union_mesh(
    dims: [usize; 3],
    cell_mm: f32,
    occupied: &dyn Fn(usize, usize, usize) -> bool,
) -> Mesh {
    let mut vertices = Vec::new();
    let mut index = HashMap::new();
    let mut triangles = Vec::new();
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
                    let mut ids = [0u32; 4];
                    for (slot, corner) in corners.iter().enumerate() {
                        ids[slot] = *index.entry(*corner).or_insert_with(|| {
                            let id = vertices.len() as u32;
                            vertices.push([
                                corner.0 as f32 * cell_mm,
                                corner.1 as f32 * cell_mm,
                                corner.2 as f32 * cell_mm,
                            ]);
                            id
                        });
                    }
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

fn main() {
    let mesh = voxel_union_mesh([24, 28, 8], 50.0, &|x, y, z| {
        let torso = (9..=14).contains(&x) && (1..=26).contains(&y);
        let arms = (17..=22).contains(&y);
        (torso || arms) && (2..=5).contains(&z)
    });
    eprintln!(
        "mesh verts={} tris={}",
        mesh.vertices.len(),
        mesh.triangles.len()
    );
    let opts = AutoRigOptions {
        voxel_resolution: 24,
        max_joints: 10,
        skin: SkinOptions {
            use_neural: true,
            ..SkinOptions::default()
        },
    };
    let t0 = std::time::Instant::now();
    let result = auto_rig(&mesh, &opts).unwrap();
    eprintln!("elapsed_ms={:.2}", t0.elapsed().as_secs_f64() * 1000.0);
    eprintln!("report={:?}", result.report);
    for j in &result.skeleton.joints {
        eprintln!("{j:?}");
    }
}
