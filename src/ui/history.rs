//! Undo / redo with gesture coalescing, so one drag is one undo step.

/// Edits on the same band or control closer together than this merge into one step.
const COALESCE_SECS: f64 = 0.8;
const LIMIT: usize = 100;

/// Identifies what produced an edit.
#[derive(Clone, Copy, PartialEq)]
pub struct EditSource {
    /// Pointer press the edit belongs to, while the button is (or was just) held.
    pub gesture: Option<u64>,
    /// EQ band for wheel, keyboard and drag edits.
    pub band: Option<usize>,
    pub at: f64,
}

pub struct History<T> {
    undo: Vec<T>,
    redo: Vec<T>,
    last: Option<EditSource>,
}

impl<T> Default for History<T> {
    fn default() -> Self {
        Self {
            undo: Vec::new(),
            redo: Vec::new(),
            last: None,
        }
    }
}

impl<T> History<T> {
    /// Remember `before`, the value prior to an edit.
    pub fn record(&mut self, before: T, source: EditSource) {
        self.redo.clear();
        let merge = self.last.is_some_and(|l| {
            (source.gesture.is_some() && source.gesture == l.gesture)
                || (source.band.is_some()
                    && source.band == l.band
                    && source.at - l.at < COALESCE_SECS)
        });
        self.last = Some(source);
        if merge {
            return;
        }
        if self.undo.len() == LIMIT {
            self.undo.remove(0);
        }
        self.undo.push(before);
    }

    pub fn undo(&mut self, current: T) -> Option<T> {
        self.last = None;
        let previous = self.undo.pop()?;
        self.redo.push(current);
        Some(previous)
    }

    pub fn redo(&mut self, current: T) -> Option<T> {
        self.last = None;
        let next = self.redo.pop()?;
        self.undo.push(current);
        Some(next)
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }
}
