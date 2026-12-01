//! Subtitle placeholder types (M1: type only, no parsing/rendering yet).

use kinora_core::Micros;

/// One timed subtitle cue.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Subtitle {
    pub start: Micros,
    pub end: Micros,
    pub text: String,
}

impl Subtitle {
    /// Whether the cue is visible at `pos`.
    pub fn active_at(&self, pos: Micros) -> bool {
        pos >= self.start && pos < self.end
    }
}
