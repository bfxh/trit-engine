//! Compares hole-filling policies on the same warp: how much of the hole each
//! one covers, and how far the stretch policy has to reach to do it.
//!
//! ```text
//! cargo run -p trit-view-adapter --example hole_fill_demo
//! ```
//!
//! Scene: 64x24, a near slab at 2 m over the middle and a striped background at
//! 20 m, camera translated 1.2 m to the right. ASCII: `#` written, `.` border
//! hole, `o` disocclusion, `*` a pixel the fill pass produced (from a donor, or
//! from the previous frame).

use trit_view_adapter::{
    fill_holes, warp_frame, DepthFrame, Hole, HoleFill, WarpSource, WarpedFrame,
};
use trit_view_adapter::{CameraPose, DepthWarp};

const W: u32 = 64;
const H: u32 = 24;

fn source() -> WarpSource {
    WarpSource::new(CameraPose::new(0.0, 0.0), W as f32 / H as f32)
}

fn scene() -> DepthFrame {
    let mut color = Vec::with_capacity((W * H) as usize);
    let mut depth = Vec::with_capacity((W * H) as usize);
    for _y in 0..H {
        for x in 0..W {
            // Background carries a stripe pattern, so a stretched donor shows up
            // as a flat run where stripes should continue.
            if (16..40).contains(&x) {
                color.push([40, 90, 200, 255]);
                depth.push(2.0);
            } else if (x / 4) % 2 == 0 {
                color.push([180, 180, 180, 255]);
                depth.push(20.0);
            } else {
                color.push([90, 90, 90, 255]);
                depth.push(20.0);
            }
        }
    }
    DepthFrame::new(W, H, color, depth).expect("well formed")
}

fn ascii(before: &WarpedFrame, after: &WarpedFrame) -> String {
    let mut out = String::with_capacity(((W + 1) * H) as usize);
    for y in 0..H {
        for x in 0..W {
            let idx = (y * W + x) as usize;
            let was_hole = before.holes()[idx] != Hole::None;
            let filled = after.color()[idx] != [0, 0, 0, 0];
            out.push(match (was_hole, filled) {
                (false, _) => '#',
                (true, true) => '*',
                (true, false) => match before.holes()[idx] {
                    Hole::Border => '.',
                    _ => 'o',
                },
            });
        }
        out.push('\n');
    }
    out
}

fn main() {
    let frame = scene();
    let warp = DepthWarp::between(source(), source(), [1.2, 0.0, 0.0]);
    let warped = warp_frame(&frame, &warp);

    println!(
        "warp: covered {}/{} px, border {}, disocclusion {}",
        warped.written(),
        W * H,
        warped.border_holes(),
        warped.disocclusions()
    );
    println!("\n--- no fill ---\n{}", ascii(&warped, &warped));

    let mut stretched = warped.clone();
    let stats = fill_holes(&mut stretched, HoleFill::RowStretch, None);
    println!(
        "--- row stretch: filled {}, unfilled {}, donor mean {:.1} px, p95 {} px, max {} px, >8 px {} ---",
        stats.filled,
        stats.unfilled,
        stats.donor_mean_px,
        stats.donor_p95_px,
        stats.donor_max_px,
        stats.long_stretches
    );
    println!("{}", ascii(&warped, &stretched));

    // A previous frame from a smaller camera motion is what the temporal fill
    // would actually have in hand: it covered less of the right edge, so part of
    // today's border hole already has content one frame old.
    let previous = warp_frame(
        &frame,
        &DepthWarp::between(source(), source(), [0.6, 0.0, 0.0]),
    );
    let mut temporal = warped.clone();
    let stats = fill_holes(&mut temporal, HoleFill::Temporal, Some(&previous));
    println!(
        "--- temporal: filled {} ({} from the previous frame), unfilled {} ---",
        stats.filled, stats.from_previous, stats.unfilled
    );
    println!("{}", ascii(&warped, &temporal));

    println!("# written, . border hole, o disocclusion, * produced by the fill pass");
}
