//! `SpaceSim`: stepping, contact observation and the swept collision pass.

use super::*;

impl SpaceSim {
    /// Advance every mover in this space by `dt_ns`.
    pub(super) fn step(&mut self, dt_ns: u64, options: StepOptions) -> SpaceStats {
        let StepOptions {
            max_slides,
            push_passes,
            swept,
            sweep_passes,
            impulses,
            contacts,
        } = options;
        self.ensure_grid();
        let mut stats = SpaceStats::default();
        for mover in self.movers.iter_mut() {
            mover.prev = mover.body;
            mover.asked = scale(mover.velocity_mm_s, dt_ns);
            mover.plan = mover.asked;
        }
        if swept {
            let (clamped, impulses) = self.swept_pass(sweep_passes, impulses);
            stats.clamped = clamped;
            stats.impulses = impulses;
        }
        let Self {
            grid,
            movers,
            slider,
            statics,
            ..
        } = self;
        let shaped_statics = statics.iter().any(|wall| wall.shape().is_capsule());
        for mover in movers.iter_mut() {
            let filter = LayerFilter::new(statics, mover.layer, mover.mask);
            mover.last = match mover.shape {
                Shape::Box if shaped_statics => {
                    slider.slide_filtered_shapes(grid, mover.prev, mover.plan, max_slides, filter)
                }
                Shape::Box => {
                    slider.slide_filtered(grid, mover.prev, mover.plan, max_slides, filter)
                }
                Shape::Capsule(capsule) => slider.capsule_filtered(
                    grid,
                    mover.prev.center(),
                    capsule,
                    mover.plan,
                    max_slides,
                    filter,
                ),
            };
            mover.body = mover.last.to;
            // A static eats the velocity it blocked, not just the millimetres.
            // Without this a body pressed against a wall keeps reporting speed it
            // never spends, and the next push it receives starts from a lie.
            for axis in 0..3 {
                if mover.plan[axis] != 0 && mover.last.delta[axis] != mover.plan[axis] {
                    mover.velocity_mm_s[axis] = 0;
                }
            }
            let wanted = mover.asked != [0, 0, 0];
            let moved = mover.last.delta;
            let moved_sq = moved[0] * moved[0] + moved[1] * moved[1] + moved[2] * moved[2];
            if wanted && moved_sq <= 1 {
                mover.blocked_ticks = mover.blocked_ticks.saturating_add(1);
            } else {
                mover.blocked_ticks = 0;
            }
            stats.bodies += 1;
            stats.slides += u64::from(mover.last.slides);
            stats.pushed_mm += mover.last.pushed_mm;
            if mover.last.delta != mover.asked {
                stats.blocked += 1;
            }
        }
        let (pushed, separated_mm) = self.resolve_pushes(max_slides, push_passes);
        stats.pushed = pushed;
        // `pushed_mm` is the depenetration this step actually applied: pair
        // separation plus anything a wall clamp had to undo. It used to count
        // only the clamp, so a heap of bodies reported `pushed = 10, pushed_mm = 0`.
        stats.pushed_mm += separated_mm;
        if contacts {
            self.observe_contacts();
            stats.contacts = self.contacts.len() as u64;
        } else {
            self.contacts.clear();
        }
        self.last = stats;
        stats
    }

    /// Rebuild the touching pairs after the step.
    ///
    /// Broad phase is a grid of the mover boxes grown by [`SKIN_MM`], then an
    /// exact `contact` on the real boxes. Statics use the space's static grid the
    /// same way. This is deliberately an observation, not a fifth solver pass:
    /// the pair is already resting where the solver put it.
    pub(super) fn observe_contacts(&mut self) {
        self.contacts.clear();
        self.mover_grid.clear();
        // Each side of a body pair keeps one skin, so a stopped pair can sit
        // `2 * SKIN_MM` apart. Query one further: the grown boxes must overlap
        // strictly for `Grid` to return them.
        let eps = SKIN_MM * 2;
        let reach = eps + 1;
        for mover in &self.movers {
            self.mover_grid.insert(mover.body.expanded(reach));
        }
        for (ia, ib) in self.mover_grid.pairs() {
            let a = &self.movers[ia as usize];
            let b = &self.movers[ib as usize];
            if !a.interacts_with(b) || pair_is_ignored(&self.ignored_pairs, a.id, b.id) {
                continue;
            }
            let (body, other, depth, axis, normal) =
                if let Some((distance, normal)) = capsule_pair_distance(a, b) {
                    if distance > eps as f64 {
                        continue;
                    }
                    let (body, other, normal) = if a.id <= b.id {
                        (a.id, b.id, normal)
                    } else {
                        (b.id, a.id, [-normal[0], -normal[1], -normal[2]])
                    };
                    (
                        body,
                        other,
                        -(distance.round() as i64),
                        dominant_axis(normal),
                        normal_mm(normal),
                    )
                } else {
                    let Some((depth, axis)) = a.body.contact(&b.body, eps) else {
                        continue;
                    };
                    let (body, other, body_box, other_box) = if a.id <= b.id {
                        (a.id, b.id, &a.body, &b.body)
                    } else {
                        (b.id, a.id, &b.body, &a.body)
                    };
                    let sign = if body_box.center()[axis] >= other_box.center()[axis] {
                        1
                    } else {
                        -1
                    };
                    let mut normal = [0i64; 3];
                    normal[axis] = sign * 1_000;
                    (body, other, depth, axis as u8, normal)
                };
            self.contacts.push(Contact {
                space: self.space,
                body,
                other: ContactOther::Body(other),
                depth_mm: depth,
                axis,
                normal,
            });
        }
        let Self {
            grid,
            movers,
            contacts,
            statics,
            ..
        } = self;
        let mut ids = Vec::new();
        for mover in movers.iter() {
            grid.query_into(mover.body.expanded(reach), &mut ids);
            for &index in ids.iter() {
                let Some(wall) = statics.get(index as usize) else {
                    continue;
                };
                if !wall.interacts_with(mover.layer, mover.mask) {
                    continue;
                }
                let wall_box = wall.aabb();
                let wall_shape = wall.shape();
                let (depth, axis, normal) = if mover.shape.is_capsule() || wall_shape.is_capsule() {
                    let (gap, normal) = crate::slide::static_gap(
                        mover.shape,
                        &mover.body,
                        center_f64(&mover.body),
                        &wall_box,
                        wall_shape,
                    );
                    if gap > eps as f64 {
                        continue;
                    }
                    (
                        -(gap.round() as i64),
                        dominant_axis(normal),
                        normal_mm(normal),
                    )
                } else {
                    let Some((depth, axis)) = mover.body.contact(&wall_box, eps) else {
                        continue;
                    };
                    let sign = if mover.body.center()[axis] >= wall_box.center()[axis] {
                        1
                    } else {
                        -1
                    };
                    let mut normal = [0i64; 3];
                    normal[axis] = sign * 1_000;
                    (depth, axis as u8, normal)
                };
                contacts.push(Contact {
                    space: self.space,
                    body: mover.id,
                    other: ContactOther::Static(wall.id()),
                    depth_mm: depth,
                    axis,
                    normal,
                });
            }
        }
        contacts.sort_unstable_by_key(|contact| {
            (contact.body, contact.other.rank(), contact.other.id())
        });
    }

    /// Cut every mover's request at the first time another body is in the way.
    ///
    /// Broad phase is the swept box (`prev ∪ prev + plan`), narrow phase is
    /// [`sweep_toi_axis`] on the relative motion, so a pair that would cross
    /// completely inside one step is caught: that is the case an end-of-step
    /// overlap check cannot see at all.
    ///
    /// Four decisions worth naming:
    ///
    /// - **Repeated until nothing changes, at most `passes` times.** One pass is
    ///   order-independent but does not propagate down a queue: the second body
    ///   still plans as if the first had kept going, so it drives into it. Each
    ///   extra pass re-measures against the plans the previous pass produced, which
    ///   is one link of chain per pass — the same budget story as the
    ///   depenetration passes.
    /// - **Positions are split evenly, momentum is not.** Both sides lose their
    ///   share of the step, so a 1 kg body stops a 9 kg one just as well as the
    ///   other way round. What speeds are left afterwards is a separate question,
    ///   answered by [`Self::apply_impulse`]: an inelastic exchange weighted by
    ///   mass, which is what makes a pusher push instead of merely stop.
    /// - **Touching blocks, overlapping does not.** A pair that is already touching
    ///   reports a time of impact of zero; that is a hard stop, not a pass. A pair
    ///   that is already *inside* each other is left to the depenetration pass,
    ///   because freezing it at time zero would make the overlap permanent.
    /// - **The time of impact is measured on the straight request**, not on the
    ///   path `move_and_slide` would take, because that path is only known after
    ///   statics are resolved. A body sliding along a wall is therefore stopped
    ///   by things it would have slid past.
    pub(super) fn swept_pass(&mut self, passes: u8, impulses: bool) -> (u64, u64) {
        if self.movers.len() < 2 || passes == 0 {
            return (0, 0);
        }
        let mut touched = vec![false; self.movers.len()];
        let mut impulse_count = 0;
        for _ in 0..passes {
            self.mover_grid.clear();
            for mover in &self.movers {
                let swept = mover.prev.union(&mover.prev.translated(mover.plan));
                self.mover_grid.insert(swept);
            }
            let pairs = self.mover_grid.pairs();
            if pairs.is_empty() {
                break;
            }
            // Per mover: the smallest time of impact and how it arrived. A box
            // pair records a face axis; a capsule pair records the exact normal
            // (which can be diagonal) so the plan is clipped by a plane, not a
            // box slab.
            let mut limit = vec![1.0f32; self.movers.len()];
            let mut face = vec![usize::MAX; self.movers.len()];
            let mut plane: Vec<Option<[f64; 3]>> = vec![None; self.movers.len()];
            // Pairs that arrive inside this pass, for the momentum exchange.
            let mut contacts: Vec<(usize, usize, usize)> = Vec::new();
            let mut capsule_contacts: Vec<(usize, usize, [f64; 3])> = Vec::new();
            for (ia, ib) in pairs {
                let (ia, ib) = (ia as usize, ib as usize);
                let (a, b) = (&self.movers[ia], &self.movers[ib]);
                if !a.interacts_with(b) || pair_is_ignored(&self.ignored_pairs, a.id, b.id) {
                    continue;
                }
                if a.shape.is_capsule() || b.shape.is_capsule() {
                    let Some((t, normal)) = capsule_pair_toi(a, b) else {
                        continue;
                    };
                    if t < 1.0 {
                        capsule_contacts.push((ia, ib, normal));
                    }
                    let t = t as f32;
                    if t < limit[ia] {
                        limit[ia] = t;
                        face[ia] = usize::MAX;
                        plane[ia] = Some(normal);
                    }
                    if t < limit[ib] {
                        limit[ib] = t;
                        face[ib] = usize::MAX;
                        plane[ib] = Some([-normal[0], -normal[1], -normal[2]]);
                    }
                    continue;
                }
                let rel = [
                    a.plan[0] - b.plan[0],
                    a.plan[1] - b.plan[1],
                    a.plan[2] - b.plan[2],
                ];
                if rel == [0, 0, 0] {
                    // Same motion, or both still: nothing can be learned from a sweep.
                    continue;
                }
                let Some((mut t, axis)) = sweep_toi_axis(&a.prev, rel, &b.prev) else {
                    continue;
                };
                if t <= 0.0 {
                    // Zero time of impact is either "they touch" (a hard stop) or
                    // "they already overlap" (depenetration's problem).
                    if a.prev.overlaps(&b.prev) {
                        continue;
                    }
                    t = 0.0;
                }
                if t < 1.0 {
                    contacts.push((ia, ib, axis));
                }
                if t < limit[ia] {
                    limit[ia] = t;
                    face[ia] = axis;
                    plane[ia] = None;
                }
                // The b side arrives through the opposite face of the same slab.
                if t < limit[ib] {
                    limit[ib] = t;
                    face[ib] = axis;
                    plane[ib] = None;
                }
            }
            let mut any = false;
            for index in 0..self.movers.len() {
                if limit[index] >= 1.0 {
                    continue;
                }
                let mover = &mut self.movers[index];
                let plan = match plane[index] {
                    Some(normal) => clamp_to_normal(mover.plan, limit[index], normal),
                    None => clamp_to(mover.plan, limit[index], face[index]),
                };
                if plan == mover.plan {
                    continue;
                }
                mover.plan = plan;
                touched[index] = true;
                any = true;
            }
            if impulses {
                for (ia, ib, axis) in contacts {
                    impulse_count += u64::from(self.apply_impulse(ia, ib, axis));
                }
                for (ia, ib, normal) in capsule_contacts {
                    impulse_count += u64::from(self.apply_impulse_normal(ia, ib, normal));
                }
            }
            if !any {
                break;
            }
        }
        let clamped = touched.iter().filter(|touched| **touched).count() as u64;
        (clamped, impulse_count)
    }
}
