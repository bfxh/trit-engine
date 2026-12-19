//! Snapshot-based key edges, named actions and digital axes.

use std::collections::BTreeMap;

use crate::InputFrame;

/// Normalized key state and edges from complete [`InputFrame::held`] snapshots.
///
/// Events do not affect this state. A key pressed and released between snapshots
/// has no edge here; repeated held keys never produce another press.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InputState {
    held: Vec<u32>,
    previous: Vec<u32>,
}

impl InputState {
    /// An empty state with no edges.
    pub fn new() -> Self {
        Self::default()
    }

    /// Replace the held snapshot and calculate edges, normally once per frame.
    pub fn update(&mut self, frame: &InputFrame) {
        std::mem::swap(&mut self.previous, &mut self.held);
        self.held.clear();
        self.held.extend(frame.held.iter().copied());
        self.held.sort_unstable();
        self.held.dedup();
    }

    /// Whether `key` is held in the current snapshot.
    pub fn held(&self, key: u32) -> bool {
        self.held.binary_search(&key).is_ok()
    }

    /// Whether `key` became held on the latest update or reset.
    pub fn pressed(&self, key: u32) -> bool {
        self.held(key) && self.previous.binary_search(&key).is_err()
    }

    /// Whether `key` stopped being held on the latest update or reset.
    pub fn released(&self, key: u32) -> bool {
        !self.held(key) && self.previous.binary_search(&key).is_ok()
    }

    /// Current held keys, sorted and unique.
    pub fn held_keys(&self) -> &[u32] {
        &self.held
    }

    /// Release all held keys on focus loss; edges last until the next update.
    ///
    /// A second reset clears these release edges instead of emitting them again.
    pub fn reset(&mut self) {
        self.update(&InputFrame::none());
    }
}

/// One named action's snapshot and edges.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ActionState {
    /// At least one bound key is held.
    pub held: bool,
    /// The mapped action changed from inactive to held.
    pub pressed: bool,
    /// The mapped action changed from held to inactive.
    pub released: bool,
}

impl ActionState {
    /// Snapshot computed from the previous and current mapped state.
    ///
    /// `pressed` is `held && !previous` and `released` is `previous && !held`.
    pub fn between(previous: bool, held: bool) -> Self {
        Self {
            held,
            pressed: held && !previous,
            released: previous && !held,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct AxisBinding {
    positive: Vec<u32>,
    negative: Vec<u32>,
    value: i8,
}

/// A key code used by more than one binding slot.
///
/// Slots are counted per list: each action containing the key is one slot,
/// and an axis's positive and negative lists are separate slots (a key in both
/// lists of the same axis counts twice). Produced by [`ActionMap::conflicts`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyConflict {
    /// The shared key code.
    pub key: u32,
    /// Actions bound to the key (sorted by name, at most once each).
    pub actions: Vec<String>,
    /// Axes binding the key in their positive list (sorted by name).
    pub axes_positive: Vec<String>,
    /// Axes binding the key in their negative list (sorted by name).
    pub axes_negative: Vec<String>,
}

/// Case-sensitive named actions (multi-key OR) and digital axes.
///
/// Call [`Self::update`] after updating an [`InputState`]. Action edges compare
/// previous and current *mapped* states, so switching between keys of the same
/// action does not emit a release or press. Actions and axes have separate names.
///
/// Equality compares stored bindings as well as current runtime state (edges
/// and axis values).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActionMap {
    actions: BTreeMap<String, Vec<u32>>,
    states: BTreeMap<String, ActionState>,
    axes: BTreeMap<String, AxisBinding>,
}

impl ActionMap {
    /// An empty map with no bindings.
    pub fn new() -> Self {
        Self::default()
    }

    /// Bind or replace an action's keys; any held key activates it.
    ///
    /// Empty keys disable the action. Its old mapped state is preserved until
    /// the next update, which computes edges against the new binding.
    pub fn bind_action(&mut self, name: impl Into<String>, keys: impl IntoIterator<Item = u32>) {
        let name = name.into();
        self.states.entry(name.clone()).or_default();
        self.actions.insert(name, normalized_keys(keys));
    }

    /// Bind or replace an axis, with positive keys first and negative keys second.
    ///
    /// Each group is OR-ed. Both groups held (including a shared key) cancel to
    /// zero. The previous value is preserved until the next update.
    pub fn bind_axis(
        &mut self,
        name: impl Into<String>,
        positive: impl IntoIterator<Item = u32>,
        negative: impl IntoIterator<Item = u32>,
    ) {
        let axis = self.axes.entry(name.into()).or_default();
        axis.positive = normalized_keys(positive);
        axis.negative = normalized_keys(negative);
    }

    /// Update mapped action edges and axis values from the current held keys.
    ///
    /// This clears release states left by removed actions or cleared bindings.
    pub fn update(&mut self, input: &InputState) {
        self.states.retain(|name, state| {
            let Some(keys) = self.actions.get(name) else {
                return false;
            };
            let held = keys.iter().any(|key| input.held(*key));
            *state = ActionState::between(state.held, held);
            true
        });
        for axis in self.axes.values_mut() {
            let positive = axis.positive.iter().any(|key| input.held(*key));
            let negative = axis.negative.iter().any(|key| input.held(*key));
            axis.value = i8::from(positive) - i8::from(negative);
        }
    }

    /// Current action snapshot; unknown names return an inactive state.
    pub fn action(&self, name: &str) -> ActionState {
        self.states.get(name).copied().unwrap_or_default()
    }

    /// Whether the named action is held.
    pub fn held(&self, name: &str) -> bool {
        self.action(name).held
    }

    /// Whether the named action became held on the latest update.
    pub fn pressed(&self, name: &str) -> bool {
        self.action(name).pressed
    }

    /// Whether the named action was released by update, removal, clear or reset.
    pub fn released(&self, name: &str) -> bool {
        self.action(name).released
    }

    /// Current axis value: -1, 0 or 1; unknown names return zero.
    pub fn axis(&self, name: &str) -> i8 {
        self.axes.get(name).map_or(0, |axis| axis.value)
    }

    /// Remove an action, returning whether a binding existed.
    ///
    /// A held action releases immediately; pending releases remain queryable
    /// until the next update or reset. Removing an absent action changes nothing.
    pub fn remove_action(&mut self, name: &str) -> bool {
        if self.actions.remove(name).is_none() {
            return false;
        }
        if let Some(state) = self.states.get_mut(name) {
            *state = ActionState {
                released: state.held || state.released,
                ..ActionState::default()
            };
        }
        true
    }

    /// Remove an axis immediately, returning whether a binding existed.
    pub fn remove_axis(&mut self, name: &str) -> bool {
        self.axes.remove(name).is_some()
    }

    /// Remove all bindings and zero axes, releasing held actions immediately.
    ///
    /// Pending releases remain queryable until the next update or reset.
    pub fn clear(&mut self) {
        self.actions.clear();
        self.axes.clear();
        self.states.retain(|_, state| {
            *state = ActionState {
                released: state.held || state.released,
                ..ActionState::default()
            };
            state.released
        });
    }

    /// Release actions and zero axes on focus loss without removing bindings.
    ///
    /// Release edges last until the next update or reset. Reset the source and
    /// key state too, so the next update cannot reuse stale held keys.
    pub fn reset(&mut self) {
        self.states.retain(|name, state| {
            *state = ActionState::between(state.held, false);
            self.actions.contains_key(name) || state.released
        });
        for axis in self.axes.values_mut() {
            axis.value = 0;
        }
    }

    /// Names of all bound actions (including actions with no keys), sorted.
    ///
    /// This lists stored bindings, not transient pending-release states.
    pub fn action_names(&self) -> Vec<&str> {
        self.actions.keys().map(String::as_str).collect()
    }

    /// Keys bound to `name`, sorted and unique, or `None` if no action binding
    /// with that name exists. An action bound with no keys returns `Some(&[])`.
    pub fn action_keys(&self, name: &str) -> Option<&[u32]> {
        self.actions.get(name).map(Vec::as_slice)
    }

    /// Names of all bound axes, sorted.
    pub fn axis_names(&self) -> Vec<&str> {
        self.axes.keys().map(String::as_str).collect()
    }

    /// `(positive, negative)` key lists of axis `name`, each sorted and unique,
    /// or `None` if no axis binding with that name exists.
    pub fn axis_keys(&self, name: &str) -> Option<(&[u32], &[u32])> {
        self.axes
            .get(name)
            .map(|axis| (axis.positive.as_slice(), axis.negative.as_slice()))
    }

    /// Reports every key code used in more than one binding slot, sorted by key.
    ///
    /// Actions and axes have separate namespaces and one key may legitimately
    /// drive several actions (or both directions of an axis, which cancel);
    /// this helper only makes those overlaps visible, it never rejects them.
    /// A clean map yields an empty vector.
    pub fn conflicts(&self) -> Vec<KeyConflict> {
        use std::collections::BTreeMap;
        type SlotUses = (Vec<String>, Vec<String>, Vec<String>);
        let mut slots: BTreeMap<u32, SlotUses> = BTreeMap::new();
        for (name, keys) in &self.actions {
            for key in keys {
                slots.entry(*key).or_default().0.push(name.clone());
            }
        }
        for (name, axis) in &self.axes {
            for key in &axis.positive {
                slots.entry(*key).or_default().1.push(name.clone());
            }
            for key in &axis.negative {
                slots.entry(*key).or_default().2.push(name.clone());
            }
        }
        slots
            .into_iter()
            .filter_map(|(key, (actions, axes_positive, axes_negative))| {
                let uses = actions.len() + axes_positive.len() + axes_negative.len();
                (uses > 1).then_some(KeyConflict {
                    key,
                    actions,
                    axes_positive,
                    axes_negative,
                })
            })
            .collect()
    }
}

fn normalized_keys(keys: impl IntoIterator<Item = u32>) -> Vec<u32> {
    let mut keys: Vec<_> = keys.into_iter().collect();
    keys.sort_unstable();
    keys.dedup();
    keys
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{InputEvent, InputKind, InputSource, QueueInput, Record};

    const W: u32 = 87;
    const UP: u32 = 38;
    const A: u32 = 65;

    fn update(input: &mut InputState, map: &mut ActionMap, keys: &[u32]) {
        input.update(&InputFrame::held(keys.iter().copied()));
        map.update(input);
    }

    fn movement_map() -> ActionMap {
        let mut map = ActionMap::new();
        map.bind_action("forward", [W, UP, W]);
        map.bind_axis("movement", [W, UP], [A]);
        map
    }

    #[test]
    fn key_snapshots_normalize_duplicates_and_ignore_events() {
        let mut input = InputState::new();
        assert_eq!(input, InputState::default());
        assert!(!input.held(W));
        assert!(!input.pressed(W));
        assert!(!input.released(W));

        let mut frame = InputFrame::events(vec![InputEvent {
            frame_id: 0,
            kind: InputKind::Key,
            hit: Some(UP),
            text: None,
        }]);
        frame.held = vec![W, A, W, A];
        input.update(&frame);
        assert_eq!(input.held_keys(), &[A, W]);
        assert!(input.pressed(W));
        assert!(input.pressed(A));
        assert!(!input.held(UP), "events are not a held snapshot");

        frame.held = vec![A, W, A, W];
        input.update(&frame);
        assert!(input.held(W));
        assert!(!input.pressed(W));
        assert!(!input.released(W));

        input.update(&InputFrame::held([UP, UP]));
        assert!(input.released(W));
        assert!(input.released(A));
        assert!(input.pressed(UP));
        input.update(&InputFrame::none());
        assert!(input.released(UP), "empty snapshots release keys");
        assert!(!input.released(W), "edges last only one frame");
        input.update(&InputFrame::none());
        assert!(!input.released(UP));
    }

    #[test]
    fn key_reset_releases_once_and_allows_a_new_press() {
        let mut input = InputState::new();
        input.update(&InputFrame::held([W, A]));
        input.reset();
        assert!(input.held_keys().is_empty());
        assert!(!input.pressed(W));
        assert!(input.released(W));
        assert!(input.released(A));
        input.reset();
        assert!(!input.released(W));
        input.update(&InputFrame::held([W]));
        assert!(input.pressed(W));
    }

    #[test]
    fn multi_key_actions_compare_mapped_states_not_individual_edges() {
        let mut input = InputState::new();
        let mut map = movement_map();
        update(&mut input, &mut map, &[W, W]);
        assert!(map.pressed("forward"));
        assert!(map.held("forward"));
        assert!(!map.released("forward"));
        update(&mut input, &mut map, &[W]);
        assert!(!map.pressed("forward"), "repeats do not press again");
        update(&mut input, &mut map, &[UP]);
        assert!(input.released(W));
        assert!(input.pressed(UP));
        assert!(map.held("forward"));
        assert!(!map.pressed("forward"), "key handoff is still held");
        assert!(!map.released("forward"));
        update(&mut input, &mut map, &[W, UP]);
        update(&mut input, &mut map, &[W]);
        assert!(map.held("forward"), "releasing one binding is not release");
        assert!(!map.released("forward"));
        update(&mut input, &mut map, &[]);
        assert_eq!(map.action("forward"), ActionState::between(true, false));
        update(&mut input, &mut map, &[]);
        assert_eq!(map.action("forward"), ActionState::default());
    }

    #[test]
    fn axes_or_each_group_and_cancel_conflicts() {
        let mut input = InputState::new();
        let mut map = movement_map();
        map.bind_axis("shared", [W], [W]);
        map.bind_axis("empty", [], []);
        for (keys, expected) in [
            (vec![], 0),
            (vec![W], 1),
            (vec![UP], 1),
            (vec![W, UP, UP], 1),
            (vec![A], -1),
            (vec![W, UP, A], 0),
            (vec![], 0),
        ] {
            update(&mut input, &mut map, &keys);
            assert_eq!(map.axis("movement"), expected);
            assert_eq!(map.axis("shared"), 0);
            assert_eq!(map.axis("empty"), 0);
        }
    }

    #[test]
    fn rebinding_preserves_previous_mapped_state_until_update() {
        let mut input = InputState::new();
        let mut map = movement_map();
        update(&mut input, &mut map, &[W]);
        map.bind_action("forward", [UP]);
        assert!(map.held("forward"));
        update(&mut input, &mut map, &[UP]);
        assert_eq!(map.action("forward"), ActionState::between(true, true));

        map.bind_action("forward", [A]);
        map.bind_axis("movement", [A], [UP]);
        assert_eq!(map.axis("movement"), 1, "old value until update");
        update(&mut input, &mut map, &[UP]);
        assert!(map.released("forward"));
        assert_eq!(map.axis("movement"), -1);
        update(&mut input, &mut map, &[A]);
        assert!(map.pressed("forward"));
        assert_eq!(map.axis("movement"), 1);
        map.bind_action("forward", []);
        map.bind_axis("movement", [], []);
        update(&mut input, &mut map, &[A]);
        assert!(map.released("forward"), "empty rebinding disables actions");
        assert_eq!(map.axis("movement"), 0);
        update(&mut input, &mut map, &[A]);
        assert!(!map.released("forward"));
    }

    #[test]
    fn removal_releases_immediately_then_expires_and_can_be_rebound() {
        let mut input = InputState::new();
        let mut map = movement_map();
        update(&mut input, &mut map, &[W]);
        assert!(map.remove_action("forward"));
        assert_eq!(map.action("forward"), ActionState::between(true, false));
        assert!(!map.remove_action("forward"));
        assert!(
            map.released("forward"),
            "absent removal does not clear edges"
        );
        assert!(map.remove_axis("movement"));
        assert_eq!(map.axis("movement"), 0);
        assert!(!map.remove_axis("movement"));
        map.update(&input);
        assert_eq!(map.action("forward"), ActionState::default());
        map.bind_action("forward", [W]);
        map.update(&input);
        assert!(map.pressed("forward"));

        assert!(map.remove_action("forward"));
        map.bind_action("forward", [UP]);
        update(&mut input, &mut map, &[UP]);
        assert!(map.pressed("forward"), "re-added action starts inactive");
        assert!(!map.released("forward"));
    }

    #[test]
    fn clearing_preserves_pending_releases_but_removes_all_bindings() {
        let mut input = InputState::new();
        let mut map = movement_map();
        map.bind_action("left", [A]);
        map.bind_action("idle", []);
        update(&mut input, &mut map, &[W, A]);
        map.remove_action("forward");
        map.clear();
        assert!(map.released("forward"));
        assert!(map.released("left"));
        assert!(!map.pressed("left"));
        assert_eq!(map.action("idle"), ActionState::default());
        assert_eq!(map.axis("movement"), 0);
        map.clear();
        assert!(
            map.released("left"),
            "pending edges live until update/reset"
        );
        update(&mut input, &mut map, &[W, A]);
        assert_eq!(map.action("forward"), ActionState::default());
        assert_eq!(map.action("left"), ActionState::default());
        assert_eq!(map.axis("movement"), 0);
        assert!(!map.remove_action("idle"));
    }

    #[test]
    fn unknown_and_independent_names_are_inactive_or_separate() {
        let mut input = InputState::new();
        let mut map = ActionMap::default();
        map.bind_action("forward", [W]);
        map.bind_action("Forward", [A]);
        map.bind_axis("forward", [W], [A]);
        update(&mut input, &mut map, &[W]);
        assert!(map.held("forward"));
        assert!(!map.held("Forward"));
        assert_eq!(map.action("missing"), ActionState::default());
        assert!(!map.held("missing"));
        assert!(!map.pressed("missing"));
        assert!(!map.released("missing"));
        assert_eq!(map.axis("missing"), 0);
        map.remove_action("forward");
        assert_eq!(map.axis("forward"), 1, "axis names are independent");
        assert!(map.remove_action("Forward"));
        assert!(!map.released("Forward"), "inactive removal has no release");
    }

    #[test]
    fn focus_loss_resets_queues_keys_and_actions_without_losing_bindings() {
        let mut queue = QueueInput::new();
        let mut input = InputState::new();
        let mut map = movement_map();
        queue.push_key(0, W, true);
        input.update(&queue.poll(0));
        map.update(&input);
        queue.push_key(100, UP, true);
        queue.push_pointer(100, 1.0, 2.0);
        queue.push_event(
            100,
            InputEvent {
                frame_id: 0,
                kind: InputKind::Focus,
                hit: None,
                text: None,
            },
        );

        queue.reset();
        input.reset();
        map.reset();
        assert!(input.released(W));
        assert_eq!(map.action("forward"), ActionState::between(true, false));
        assert_eq!(map.axis("movement"), 0);
        assert!(
            queue.poll(100).is_empty(),
            "no stale queued press or motion"
        );
        input.reset();
        map.reset();
        assert!(!input.released(W));
        assert!(!map.released("forward"));
        input.update(&queue.poll(200));
        map.update(&input);
        assert!(!map.held("forward"));
        queue.push_key(201, UP, true);
        input.update(&queue.poll(201));
        map.update(&input);
        assert!(input.pressed(UP));
        assert!(map.pressed("forward"));
        assert_eq!(map.axis("movement"), 1, "reset retains bindings");
    }

    #[test]
    fn press_and_release_between_snapshots_has_no_edge() {
        let mut queue = QueueInput::new();
        queue.push_key(2, W, false);
        queue.push_key(1, W, true);
        let mut input = InputState::new();
        let mut map = movement_map();
        input.update(&queue.poll(2));
        map.update(&input);
        assert!(!input.pressed(W));
        assert!(!input.released(W));
        assert_eq!(map.action("forward"), ActionState::default());
    }

    #[test]
    fn recorded_and_replayed_action_edges_and_axes_match_live_frames() {
        let mut queue = QueueInput::new();
        for (at, key, down) in [
            (40, W, false),
            (40, UP, false),
            (50, A, false),
            (20, UP, true),
            (20, W, false),
            (10, W, true),
            (15, W, true),
            (30, W, true),
            (30, A, true),
            (60, UP, true),
            (60, UP, false),
            (70, W, true),
        ] {
            queue.push_key(at, key, down);
        }
        queue.push_pointer(30, 2.0, -1.0);
        queue.push_pointer(10, 1.0, 0.0);
        let times = [10, 15, 20, 30, 40, 50, 60, 70, 80];
        let mut input = InputState::new();
        let mut map = movement_map();
        let mut record = Record::new();
        let mut expected = Vec::new();
        for at in times {
            if at == 80 {
                queue.reset();
            }
            let frame = queue.poll(at);
            input.update(&frame);
            map.update(&input);
            expected.push((map.action("forward"), map.axis("movement"), input.clone()));
            record.record(at, frame);
        }
        assert!(expected[0].0.pressed);
        assert!(!expected[1].0.pressed);
        assert_eq!(expected[2].0, ActionState::between(true, true));
        assert_eq!(expected[3].1, 0, "opposing axis keys cancel");
        assert!(expected[4].0.released);
        assert_eq!(expected[4].1, -1);
        assert!(expected[7].0.pressed);
        assert!(expected[8].0.released, "focus-loss snapshot is recorded");

        let decoded = Record::from_text(&record.to_text()).unwrap();
        assert_eq!(decoded, record, "existing record format is unchanged");
        for one in [false, true] {
            let mut replay = decoded.clone().replay();
            let mut input = InputState::new();
            let mut map = movement_map();
            for (at, expected) in times.into_iter().zip(&expected) {
                let frame = if one {
                    replay.poll_one(at + 1_000)
                } else {
                    replay.poll(at + 1_000)
                };
                input.update(&frame);
                map.update(&input);
                assert_eq!(
                    &(map.action("forward"), map.axis("movement"), input.clone()),
                    expected
                );
            }
            assert!(replay.finished());
            input.update(&replay.poll(10_000));
            map.update(&input);
            assert_eq!(map.action("forward"), ActionState::default());
        }
    }
}
