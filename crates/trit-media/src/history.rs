//! Bounded snapshot undo/redo stack for editor documents.
//!
//! The stack is generic and value-based: callers record the state **before** a
//! mutation with [`UndoStack::record`], then pass the current state to
//! [`UndoStack::undo`] / [`UndoStack::redo`]. Redo history is discarded on the
//! next recorded change; the oldest snapshots are dropped past `capacity`.

use std::collections::VecDeque;

/// Bounded snapshot undo/redo stack.
#[derive(Clone, Debug)]
pub struct UndoStack<T> {
    past: VecDeque<T>,
    future: Vec<T>,
    capacity: usize,
}

impl<T: Clone> UndoStack<T> {
    /// Creates an empty stack retaining at most `capacity` undo snapshots
    /// (minimum 1).
    pub fn new(capacity: usize) -> Self {
        Self {
            past: VecDeque::new(),
            future: Vec::new(),
            capacity: capacity.max(1),
        }
    }

    /// Records the pre-change state `before`, clearing the redo stack.
    pub fn record(&mut self, before: T) {
        if self.past.len() >= self.capacity {
            self.past.pop_front();
        }
        self.past.push_back(before);
        self.future.clear();
    }

    /// Restores the previous snapshot into `current`, pushing the current
    /// state onto the redo stack. Returns `false` when there is nothing to
    /// undo.
    pub fn undo(&mut self, current: &mut T) -> bool {
        let Some(previous) = self.past.pop_back() else {
            return false;
        };
        let replaced = std::mem::replace(current, previous);
        self.future.push(replaced);
        true
    }

    /// Re-applies the next redo snapshot into `current`. Returns `false` when
    /// there is nothing to redo.
    pub fn redo(&mut self, current: &mut T) -> bool {
        let Some(next) = self.future.pop() else {
            return false;
        };
        let replaced = std::mem::replace(current, next);
        self.past.push_back(replaced);
        true
    }

    /// Whether an undo snapshot is available.
    pub fn can_undo(&self) -> bool {
        !self.past.is_empty()
    }

    /// Whether a redo snapshot is available.
    pub fn can_redo(&self) -> bool {
        !self.future.is_empty()
    }

    /// Number of retained undo snapshots.
    pub fn undo_len(&self) -> usize {
        self.past.len()
    }

    /// Number of retained redo snapshots.
    pub fn redo_len(&self) -> usize {
        self.future.len()
    }

    /// Maximum retained undo snapshots.
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Drops all undo and redo history.
    pub fn clear(&mut self) {
        self.past.clear();
        self.future.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undo_redo_roundtrip_and_future_cleared_on_record() {
        let mut stack: UndoStack<u32> = UndoStack::new(4);
        let mut current = 0u32;
        assert!(!stack.can_undo() && !stack.can_redo());
        assert!(!stack.undo(&mut current));
        assert!(!stack.redo(&mut current));

        stack.record(current);
        current = 1;
        stack.record(current);
        current = 2;
        assert_eq!(stack.undo_len(), 2);
        assert!(stack.can_undo());

        assert!(stack.undo(&mut current));
        assert_eq!(current, 1);
        assert!(stack.can_redo());
        assert!(stack.undo(&mut current));
        assert_eq!(current, 0);
        assert!(!stack.undo(&mut current));
        assert_eq!(stack.redo_len(), 2);

        assert!(stack.redo(&mut current));
        assert_eq!(current, 1);
        // Recording a new change drops the redo branch.
        stack.record(current);
        current = 5;
        assert!(!stack.can_redo());
        assert!(stack.undo(&mut current));
        assert_eq!(current, 1);
        assert!(stack.redo(&mut current));
        assert_eq!(current, 5);
    }

    #[test]
    fn capacity_drops_oldest_snapshots_and_clear_resets() {
        let mut stack: UndoStack<u32> = UndoStack::new(2);
        let mut current = 0u32;
        for value in 1..=5u32 {
            stack.record(current);
            current = value;
        }
        assert_eq!(stack.undo_len(), 2);
        assert_eq!(stack.capacity(), 2);
        assert!(stack.undo(&mut current));
        assert_eq!(current, 4);
        assert!(stack.undo(&mut current));
        assert_eq!(current, 3);
        assert!(!stack.undo(&mut current));
        stack.clear();
        assert!(!stack.can_undo() && !stack.can_redo());

        let mut zero: UndoStack<u32> = UndoStack::new(0);
        assert_eq!(zero.capacity(), 1);
        zero.record(7);
        let mut value = 9;
        assert!(zero.undo(&mut value));
        assert_eq!(value, 7);
    }
}
