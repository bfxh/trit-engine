//! Deterministic `HashBackend` and mixing helpers.
//!
//! Split out of `lib.rs` in round 107; same code, own module.

use super::*;

/// Deterministic fake backend used by the golden case. A real LSSMJ backend
/// must produce the same `FrameOutput` for the same `SceneFrame`.
#[derive(Debug, Default)]
pub struct HashBackend {
    pub(super) inputs: Vec<InputEvent>,
    pub(super) pointer: Option<PointerSample>,
    pub(super) submits: u64,
}

impl HashBackend {
    pub fn with_inputs(inputs: Vec<InputEvent>) -> Self {
        Self {
            inputs,
            pointer: None,
            submits: 0,
        }
    }

    pub fn with_pointer(mut self, pointer: PointerSample) -> Self {
        self.pointer = Some(pointer);
        self
    }

    /// Frames this backend was asked to draw. A loop that skips rendering must
    /// leave it unchanged.
    pub fn submits(&self) -> u64 {
        self.submits
    }
}

impl ViewBackend for HashBackend {
    fn submit(&mut self, frame: &SceneFrame) -> Result<FrameOutput, ViewError> {
        frame.validate()?;
        self.submits += 1;
        let mut hash = 0xcbf2_9ce4_8422_2325_u64;
        mix_u64(&mut hash, frame.frame_id);
        mix_u32(&mut hash, frame.snapshot.tick as u32);
        mix_u32(&mut hash, frame.snapshot.frame_id.get() as u32);
        mix_f32(&mut hash, frame.alpha);
        for channel in frame.clear_rgba {
            mix_f32(&mut hash, channel);
        }
        for instance in &frame.snapshot.instances {
            mix_u64(&mut hash, instance.id.get());
            mix_u64(&mut hash, instance.asset.get());
            for value in interpolate(instance, frame.alpha) {
                mix_f32(&mut hash, value);
            }
            if let Some(rotation) = interpolate_rotation(instance, frame.alpha) {
                for value in rotation {
                    mix_f32(&mut hash, value);
                }
            }
            mix_u32(&mut hash, instance.flags);
        }
        let hits = frame
            .ui
            .iter()
            .map(|item| HitEntry {
                id: item.id,
                rect: item.rect,
            })
            .collect();

        Ok(FrameOutput {
            frame_id: frame.frame_id,
            width: 640,
            height: 480,
            pixels_hash: hash,
            hits,
        })
    }

    fn drain_input(&mut self) -> Vec<InputEvent> {
        std::mem::take(&mut self.inputs)
    }

    fn latest_pointer(&self) -> Option<PointerSample> {
        self.pointer
    }
}

pub(super) fn mix_u64(state: &mut u64, value: u64) {
    *state ^= value;
    *state = state.wrapping_mul(0x100_0000_01b3);
}

pub(super) fn mix_u32(state: &mut u64, value: u32) {
    mix_u64(state, u64::from(value));
}

pub(super) fn mix_f32(state: &mut u64, value: f32) {
    mix_u32(state, value.to_bits());
}
