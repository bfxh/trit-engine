//! `SceneRuntimeCheckpoint`: text serialization (v1/v2) and size checks.
//!
//! Split out of `checkpoint.rs` in round 107; same code, own module.

use super::*;

impl SceneRuntimeCheckpoint {
    /// Serializes the checkpoint deterministically as canonical text.
    ///
    /// The emitted version depends on the captured state:
    ///
    /// - Version 2 text when the checkpoint carries at least one system state
    ///   or was parsed from version 2 text (see
    ///   [`SceneRuntimeCheckpoint::format_version`]).
    /// - Version 1 text otherwise, byte-identical to the historical format
    ///   (no `system_states` section). A stateless runtime checkpoint therefore
    ///   keeps producing the exact version 1 bytes.
    ///
    /// The output is canonical and byte-stable: parsing it with
    /// [`SceneRuntimeCheckpoint::from_text`] and serializing the result again
    /// produces identical bytes. This method cannot fail; use
    /// [`SceneRuntimeCheckpoint::try_to_text`] to enforce
    /// [`MAX_CHECKPOINT_BYTES`].
    #[must_use]
    pub fn to_text(&self) -> String {
        self.render_text(self.format_version() == 2)
    }

    /// Like [`SceneRuntimeCheckpoint::to_text`], but rejects a document above
    /// [`MAX_CHECKPOINT_BYTES`] with
    /// [`SceneRuntimeError::CheckpointTooLarge`].
    pub fn try_to_text(&self) -> Result<String, SceneRuntimeError> {
        self.check_serialized_size(self.to_text())
    }

    /// Serializes the checkpoint deterministically as canonical version 2
    /// text, even when it has no system states (the v2 text then contains
    /// `system_states 0`).
    ///
    /// Used for migration: a version 1 checkpoint upgraded with `to_text_v2`
    /// parses back as version 2 and keeps emitting version 2 from
    /// [`SceneRuntimeCheckpoint::to_text`].
    #[must_use]
    pub fn to_text_v2(&self) -> String {
        self.render_text(true)
    }

    /// Like [`SceneRuntimeCheckpoint::to_text_v2`], but rejects a document
    /// above [`MAX_CHECKPOINT_BYTES`] with
    /// [`SceneRuntimeError::CheckpointTooLarge`].
    pub fn try_to_text_v2(&self) -> Result<String, SceneRuntimeError> {
        self.check_serialized_size(self.to_text_v2())
    }

    pub(super) fn check_serialized_size(&self, text: String) -> Result<String, SceneRuntimeError> {
        if text.len() > MAX_CHECKPOINT_BYTES {
            return Err(SceneRuntimeError::CheckpointTooLarge {
                bytes: text.len(),
                limit: MAX_CHECKPOINT_BYTES,
            });
        }
        Ok(text)
    }

    pub(super) fn render_text(&self, v2: bool) -> String {
        let mut out = String::new();
        out.push_str(if v2 {
            CHECKPOINT_HEADER_V2
        } else {
            CHECKPOINT_HEADER
        });
        out.push('\n');
        let _ = writeln!(
            out,
            "time {} {} {} {}",
            self.time.tick, self.time.elapsed_ns, self.time.delta_ns, self.time.fixed_dt_ns
        );
        let _ = writeln!(out, "accumulator_ns {}", self.accumulator_ns);
        let _ = writeln!(out, "dropped_steps {}", self.dropped_steps);

        let _ = writeln!(out, "resources {}", self.resources.len());
        for (name, value) in self.resources.iter() {
            out.push_str("resource ");
            out.push_str(name);
            out.push(' ');
            encode_value(value, &mut out);
            out.push('\n');
        }

        let _ = writeln!(out, "timers {}", self.timers.len());
        for (name, timer) in self.timers.iter() {
            let _ = writeln!(
                out,
                "timer {name} {} {} {} {} {} {} {}",
                timer.duration_ns(),
                bool_text(timer.is_repeating()),
                timer.elapsed_ns(),
                timer.total_elapsed_ns(),
                timer.times_finished(),
                bool_text(timer.is_paused()),
                bool_text(timer.is_finished()),
            );
        }

        let events = self.events.snapshot_parts();
        let _ = writeln!(out, "events_capacity {}", events.capacity);
        let _ = writeln!(out, "events_dropped {}", events.dropped);
        let _ = writeln!(out, "events_emitted_total {}", events.emitted_total);
        let _ = writeln!(out, "events_next_seq {}", events.next_seq);
        let _ = writeln!(
            out,
            "events_next_subscription_id {}",
            events.next_subscription_id
        );
        let _ = writeln!(out, "events {}", events.queue.len());
        let first_seq = events.next_seq.saturating_sub(events.queue.len() as u64);
        for (index, record) in events.queue.iter().enumerate() {
            let seq = first_seq.saturating_add(index as u64);
            let _ = write!(out, "event {seq} {} {} ", record.tick, record.name);
            encode_value(&record.payload, &mut out);
            out.push('\n');
        }
        let _ = writeln!(out, "subscriptions {}", events.subscriptions.len());
        for subscription in &events.subscriptions {
            let _ = write!(
                out,
                "subscription {} {} {} ",
                subscription.id, subscription.next_seq, subscription.missed
            );
            match &subscription.filter {
                EventFilter::All => out.push_str("all"),
                EventFilter::Name(name) => {
                    out.push_str("name ");
                    out.push_str(name);
                }
            }
            out.push('\n');
        }

        if v2 {
            let _ = writeln!(out, "system_states {}", self.system_states.len());
            for (name, state) in &self.system_states {
                out.push_str("system ");
                encode_escaped_string(name, &mut out);
                let _ = writeln!(out, " {}", state.len());
                out.push_str(state);
                out.push('\n');
            }
        }

        let _ = writeln!(out, "scene_bytes {}", self.scene_text.len());
        out.push_str(&self.scene_text);
        out
    }
}
