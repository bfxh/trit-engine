//! Prints a tiny ASCII map of a warped frame.
//!
//! `#` covered by the old frame, `.` border hole (content that left the frame),
//! `o` interior hole (background revealed behind the near slab). The numbers at
//! the bottom are what a GPU pass has to reproduce.

use trit_view_adapter::{warp_frame, CameraPose, DepthFrame, DepthWarp, Hole, WarpSource};

const W: u32 = 64;
const H: u32 = 24;

fn main() {
    let aspect = W as f32 / H as f32;

    // Near slab at 2 m over columns 12..28, background at 20 m.
    let mut color = Vec::with_capacity((W * H) as usize);
    let mut depth = Vec::with_capacity((W * H) as usize);
    for _y in 0..H {
        for x in 0..W {
            if (12..28).contains(&x) {
                color.push([200, 160, 90, 255]);
                depth.push(2.0);
            } else {
                color.push([40, 60, 90, 255]);
                depth.push(20.0);
            }
        }
    }
    let frame = DepthFrame::new(W, H, color, depth).expect("well formed");

    let pose = CameraPose::new(0.0, 0.0);
    let source = WarpSource::new(pose, aspect);
    // Camera moved 0.6 m right: the near slab slides left about five times
    // faster than the background, which is what opens the hole behind it.
    let warp = DepthWarp::between(source, source, [1.2, 0.0, 0.0]);
    let out = warp_frame(&frame, &warp);

    println!("camera moved +1.2 m on X, {W}x{H}, {aspect:.2}:1\n");
    for y in 0..H {
        let mut line = String::with_capacity(W as usize);
        for x in 0..W {
            line.push(match out.holes()[(y * W + x) as usize] {
                Hole::None => '#',
                Hole::Border => '.',
                Hole::Disocclusion => 'o',
            });
        }
        println!("{line}");
    }
    println!(
        "\ncovered {} / {}   border {}   disocclusion {}",
        W as usize * H as usize - out.hole_count(),
        W as usize * H as usize,
        out.border_holes(),
        out.disocclusions()
    );
}
