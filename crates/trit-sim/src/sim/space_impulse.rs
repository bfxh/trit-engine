//! `SpaceSim`: impulses and push resolution.

use super::*;

impl SpaceSim {
    /// Trade normal velocity between two bodies that just met: one inelastic
    /// exchange weighted by mass, no restitution, no friction.
    ///
    /// Only the component along the face they met through changes; the rest of
    /// each velocity survives, so a body shoved sideways keeps sliding. Mass 0 is
    /// infinite: it keeps its velocity and the other side matches it. Returns
    /// whether anything happened — a pair already separating is left alone, which
    /// is also what stops the repeated passes from trading the same contact twice.
    pub(super) fn apply_impulse(&mut self, ia: usize, ib: usize, axis: usize) -> bool {
        let (a, b) = (&self.movers[ia], &self.movers[ib]);
        let (ma, mb) = (a.mass, b.mass);
        if ma == 0 && mb == 0 {
            return false;
        }
        // Which side is `a` on? That decides which sign of motion closes the gap.
        let sign: i64 = if a.prev.center()[axis] <= b.prev.center()[axis] {
            1
        } else {
            -1
        };
        let va = a.velocity_mm_s[axis];
        let vb = b.velocity_mm_s[axis];
        if (va - vb) * sign <= 0 {
            return false;
        }
        // The immovable side dictates: mass 0 keeps its velocity and the other
        // side takes it, which is exactly "a wall made of a body".
        let common = if ma == 0 {
            va
        } else if mb == 0 {
            vb
        } else {
            let total = ma as i128 + mb as i128;
            ((ma as i128 * va as i128 + mb as i128 * vb as i128) / total) as i64
        };
        self.movers[ia].velocity_mm_s[axis] = common;
        self.movers[ib].velocity_mm_s[axis] = common;
        true
    }

    /// The same inelastic exchange along an arbitrary unit normal.
    ///
    /// `normal` points from `b` toward `a`. The pair is approaching when the
    /// relative velocity along that normal is negative; a separating pair is
    /// left alone. Only the normal component changes, so a capsule shoved
    /// sideways keeps its tangential velocity.
    pub(super) fn apply_impulse_normal(&mut self, ia: usize, ib: usize, normal: [f64; 3]) -> bool {
        let (a, b) = (&self.movers[ia], &self.movers[ib]);
        let (ma, mb) = (a.mass, b.mass);
        if ma == 0 && mb == 0 {
            return false;
        }
        let va = a.velocity_mm_s[0] as f64 * normal[0]
            + a.velocity_mm_s[1] as f64 * normal[1]
            + a.velocity_mm_s[2] as f64 * normal[2];
        let vb = b.velocity_mm_s[0] as f64 * normal[0]
            + b.velocity_mm_s[1] as f64 * normal[1]
            + b.velocity_mm_s[2] as f64 * normal[2];
        if va - vb >= 0.0 {
            return false;
        }
        let common = if ma == 0 {
            va
        } else if mb == 0 {
            vb
        } else {
            let total = ma as f64 + mb as f64;
            (ma as f64 * va + mb as f64 * vb) / total
        };
        // Update only the normal component; the tangential part survives.
        let delta_a = [
            normal[0] * (common - va),
            normal[1] * (common - va),
            normal[2] * (common - va),
        ];
        let delta_b = [
            normal[0] * (common - vb),
            normal[1] * (common - vb),
            normal[2] * (common - vb),
        ];
        for axis in 0..3 {
            self.movers[ia].velocity_mm_s[axis] =
                (self.movers[ia].velocity_mm_s[axis] as f64 + delta_a[axis]).round() as i64;
            self.movers[ib].velocity_mm_s[axis] =
                (self.movers[ib].velocity_mm_s[axis] as f64 + delta_b[axis]).round() as i64;
        }
        true
    }

    /// Separate movers that ended the step overlapping, then push them back out
    /// of any wall they were shoved into.
    ///
    /// This is the backstop, not the main response: [`Self::swept_pass`] already
    /// stops anything that would arrive, so what is left here is what no sweep can
    /// see — bodies that were created overlapping, or pushed into each other by a
    /// clamp. It separates them and never claims they stopped each other, which is
    /// why `StepStats::pushed` is a count, not a proof of contact.
    pub(super) fn resolve_pushes(&mut self, max_slides: u8, push_passes: u8) -> (u64, i64) {
        if self.movers.len() < 2 || push_passes == 0 {
            return (0, 0);
        }
        let mut pushed = vec![false; self.movers.len()];
        // Corrections are accumulated for the whole pass and applied at once
        // (Jacobi, not Gauss-Seidel). Applying each pair as it is found lets the
        // later pairs undo the earlier ones: a row of overlapping bodies then
        // oscillates between "separated" and "overlapping by the same amount"
        // forever, no matter how many passes are bought. M1.66's gate caught
        // exactly that — 10 bodies born 10 mm apart settled at a permanent 4 mm.
        let mut delta = vec![[0i64; 3]; self.movers.len()];
        let mut applied_mm = 0i64;
        for _ in 0..push_passes {
            self.mover_grid.clear();
            for mover in &self.movers {
                self.mover_grid.insert(mover.body);
            }
            let pairs = self.mover_grid.pairs();
            if pairs.is_empty() {
                break;
            }
            delta.fill([0; 3]);
            let mut any = false;
            for (ia, ib) in pairs {
                let (ia, ib) = (ia as usize, ib as usize);
                let (a, b) = (&self.movers[ia], &self.movers[ib]);
                if !a.interacts_with(b) || pair_is_ignored(&self.ignored_pairs, a.id, b.id) {
                    continue;
                }
                if let Some((distance, normal)) =
                    capsule_pair_distance(&self.movers[ia], &self.movers[ib])
                {
                    let depth = SKIN_MM as f64 - distance;
                    if depth <= 0.0 {
                        continue;
                    }
                    let depth = depth.ceil() as i64;
                    let half = depth / 2;
                    let rest = depth - half;
                    let shift_a = normal_shift(normal, half);
                    let shift_b = normal_shift(normal, rest);
                    for axis in 0..3 {
                        delta[ia][axis] += shift_a[axis];
                        delta[ib][axis] -= shift_b[axis];
                    }
                    pushed[ia] = true;
                    pushed[ib] = true;
                    any = true;
                    continue;
                }
                if self.movers[ia].shape.is_capsule() || self.movers[ib].shape.is_capsule() {
                    continue;
                }
                let (a, b) = (self.movers[ia].body, self.movers[ib].body);
                let Some((depth, axis, sign)) = b.separation(&a) else {
                    continue;
                };
                if depth <= 0 {
                    continue;
                }
                // Half each, remainder to the later body so both always move.
                let half = depth / 2;
                let rest = depth - half;
                delta[ib][axis] += sign * rest;
                delta[ia][axis] -= sign * half;
                pushed[ia] = true;
                pushed[ib] = true;
                any = true;
            }
            if !any {
                break;
            }
            for (mover, correction) in self.movers.iter_mut().zip(delta.iter()) {
                if *correction != [0, 0, 0] {
                    mover.body = mover.body.translated(*correction);
                    applied_mm += correction.iter().map(|by| by.abs()).sum::<i64>();
                }
            }
        }
        let Self {
            grid,
            movers,
            slider,
            statics,
            ..
        } = self;
        let shaped_statics = statics.iter().any(|wall| wall.shape().is_capsule());
        let mut count = 0;
        for (index, mover) in movers.iter_mut().enumerate() {
            if !pushed[index] {
                continue;
            }
            count += 1;
            // A push can put a mover inside a wall; zero-delta slide is the
            // depenetration pass, and it must not pretend the mover moved.
            let filter = LayerFilter::new(statics, mover.layer, mover.mask);
            let clamp = match mover.shape {
                Shape::Box if shaped_statics => {
                    slider.slide_filtered_shapes(grid, mover.body, [0; 3], max_slides, filter)
                }
                Shape::Box => slider.slide_filtered(grid, mover.body, [0; 3], max_slides, filter),
                Shape::Capsule(capsule) => slider.capsule_filtered(
                    grid,
                    mover.body.center(),
                    capsule,
                    [0; 3],
                    max_slides,
                    filter,
                ),
            };
            mover.body = clamp.to;
            mover.last.to = clamp.to;
            mover.last.pushed_mm += clamp.pushed_mm;
            applied_mm += clamp.pushed_mm;
        }
        (count, applied_mm)
    }
}
