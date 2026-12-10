//! Caller-timed quick-time inputs and localized dialogue reveal.

use std::sync::Arc;

use crate::{seconds, unit};

/// A closed interval in seconds from the start of a timing track.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimingWindow {
    pub start: f32,
    pub end: f32,
}

impl TimingWindow {
    fn valid(self, duration: f32) -> bool {
        0.0 <= self.start && self.start <= self.end && self.end <= duration
    }

    fn contains(self, elapsed: f64, tolerance: f64) -> bool {
        elapsed >= f64::from(self.start) - tolerance && elapsed <= f64::from(self.end) + tolerance
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimingOutcome {
    Hit,
    Sweet,
    Miss,
    Expired,
}

/// One timing attempt with an optional narrower sweet window for active reloads.
#[derive(Debug)]
pub struct TimingTrack {
    duration: f32,
    success: TimingWindow,
    sweet: Option<TimingWindow>,
    latency_tolerance: f32,
    elapsed: f64,
    outcome: Option<TimingOutcome>,
}

impl TimingTrack {
    /// Latency tolerance extends both ends of each window and gives the track the
    /// same grace period after its nominal duration. The sweet window takes priority.
    pub fn new(
        duration: f32,
        success: TimingWindow,
        sweet: Option<TimingWindow>,
        latency_tolerance: f32,
    ) -> Option<Self> {
        if !duration.is_finite()
            || duration <= 0.0
            || !latency_tolerance.is_finite()
            || latency_tolerance < 0.0
            || !success.valid(duration)
            || sweet.is_some_and(|window| {
                !window.valid(duration) || window.start < success.start || window.end > success.end
            })
        {
            return None;
        }
        Some(Self {
            duration,
            success,
            sweet,
            latency_tolerance,
            elapsed: 0.0,
            outcome: None,
        })
    }

    pub fn progress(&self) -> f32 {
        let duration = f64::from(self.duration);
        unit((self.elapsed.min(duration) / duration) as f32)
    }

    pub fn outcome(&self) -> Option<TimingOutcome> {
        self.outcome
    }

    /// Advances by host-supplied seconds and returns an expiry only on its transition.
    pub fn tick(&mut self, dt: f32) -> Option<TimingOutcome> {
        if self.outcome.is_some() {
            return None;
        }
        self.elapsed += f64::from(seconds(dt));
        let deadline = f64::from(self.duration) + f64::from(self.latency_tolerance);
        if self.elapsed > deadline {
            self.elapsed = deadline;
            self.outcome = Some(TimingOutcome::Expired);
        }
        self.outcome
    }

    /// Judges one routed press at the current elapsed time. An attempt settles once.
    pub fn press(&mut self) -> Option<TimingOutcome> {
        if self.outcome.is_some() {
            return None;
        }
        let tolerance = f64::from(self.latency_tolerance);
        let outcome = if self
            .sweet
            .is_some_and(|window| window.contains(self.elapsed, tolerance))
        {
            TimingOutcome::Sweet
        } else if self.success.contains(self.elapsed, tolerance) {
            TimingOutcome::Hit
        } else {
            TimingOutcome::Miss
        };
        self.outcome = Some(outcome);
        self.outcome
    }

    pub fn reset(&mut self) {
        self.elapsed = 0.0;
        self.outcome = None;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogAdvance {
    CompletedLine,
    AdvanceRequested,
}

/// Reveals a host-localized line on extended Unicode grapheme cluster boundaries without
/// mid-line layout reflow.
///
/// Use [`Self::apply_to_tree`] (or [`Self::full_text`] + [`Self::visible_chars_for_motion`]) so
/// `fret-core` shapes the complete wrapped paragraph once and reveals glyphs post-shaping via
/// `TextStyle::visible_chars`.
#[derive(Debug)]
pub struct DialogBox {
    line: Arc<str>,
    total_chars: usize,
    visible_chars: usize,
    visible_bytes: usize,
    seconds_per_character: f64,
    until_next_character: f64,
    advance_requested: bool,
}

impl DialogBox {
    pub fn new(line: impl Into<Arc<str>>, characters_per_second: f32) -> Option<Self> {
        if !characters_per_second.is_finite() || characters_per_second <= 0.0 {
            return None;
        }
        let line: Arc<str> = line.into();
        let total_chars = fret_core::text::reveal_grapheme_count(&line);
        let delay = f64::from(characters_per_second).recip();
        Some(Self {
            line,
            total_chars,
            visible_chars: 0,
            visible_bytes: 0,
            seconds_per_character: delay,
            until_next_character: delay,
            advance_requested: false,
        })
    }

    /// Starts the host's next line, including when consecutive lines share the same text.
    pub fn set_line(&mut self, line: impl Into<Arc<str>>) {
        self.line = line.into();
        self.total_chars = fret_core::text::reveal_grapheme_count(&self.line);
        self.visible_chars = 0;
        self.visible_bytes = 0;
        self.until_next_character = self.seconds_per_character;
        self.advance_requested = false;
    }

    /// Complete text for one-shot shaping so line breaks remain stable during reveal.
    pub fn full_text(&self) -> &str {
        &self.line
    }

    /// Total extended Unicode grapheme clusters in the active line.
    pub fn total_chars(&self) -> usize {
        self.total_chars
    }

    /// Number of extended Unicode grapheme clusters currently revealed (for `TextStyle::visible_chars`).
    pub fn visible_chars(&self) -> usize {
        self.visible_chars
    }

    /// Returns the full character count immediately when `reduced_motion` is active.
    pub fn visible_chars_for_motion(&self, reduced_motion: bool) -> usize {
        if reduced_motion {
            self.total_chars
        } else {
            self.visible_chars
        }
    }

    pub fn visible_text(&self) -> &str {
        &self.line[..self.visible_bytes]
    }

    pub fn is_complete(&self) -> bool {
        self.visible_bytes == self.line.len()
    }

    /// Synchronizes a `UiTree` text node using post-shaping `visible_chars` reveal.
    ///
    /// Sets the complete line only when the underlying string changes, then updates
    /// `TextStyle::visible_chars` so wrapped lines never reflow or jump words mid-reveal.
    pub fn apply_to_tree(
        &self,
        tree: &mut fret_core::UiTree,
        text_node: fret_core::NodeId,
        reduced_motion: bool,
    ) -> bool {
        let already_same = matches!(
            tree.text_content(text_node),
            Some(fret_core::text::TextContent::Plain(current)) if current == self.line.as_ref()
        );
        if !already_same
            && tree
                .set_text_authoritative(text_node, self.line.as_ref())
                .is_err()
        {
            return false;
        }
        let target_visible = if reduced_motion || self.is_complete() {
            None
        } else {
            Some(u32::try_from(self.visible_chars).unwrap_or(u32::MAX))
        };
        if tree.text_style(text_node).and_then(|s| s.visible_chars) != target_visible
            && let Ok(mut node) = tree.node_mut(text_node)
        {
            let value = match target_visible {
                Some(count) => fret_core::UiValue::I64(i64::from(count)),
                None => fret_core::UiValue::Null,
            };
            let _ = node.apply_property("visible-chars", &value);
            return true;
        }
        !already_same
    }

    /// Reveals any extended grapheme clusters due this frame, carrying fractional time between ticks.
    pub fn tick(&mut self, dt: f32) -> bool {
        let mut remaining = f64::from(seconds(dt));
        let before = self.visible_bytes;
        while let Some(grapheme) =
            fret_core::text::next_reveal_grapheme(&self.line[self.visible_bytes..])
        {
            if remaining < self.until_next_character {
                self.until_next_character -= remaining;
                break;
            }
            remaining -= self.until_next_character;
            self.visible_bytes += grapheme.len();
            self.visible_chars += 1;
            self.until_next_character = self.seconds_per_character * pause_weight(grapheme);
        }
        before != self.visible_bytes
    }

    /// A press first completes a revealing line. A press on a complete line requests
    /// advancement once, until the host supplies the next line.
    pub fn press_advance(&mut self) -> Option<DialogAdvance> {
        if !self.is_complete() {
            self.visible_bytes = self.line.len();
            self.visible_chars = self.total_chars;
            return Some(DialogAdvance::CompletedLine);
        }
        if self.advance_requested {
            return None;
        }
        self.advance_requested = true;
        Some(DialogAdvance::AdvanceRequested)
    }
}

fn pause_weight(grapheme: &str) -> f64 {
    if grapheme == "\r\n" {
        return 3.0;
    }
    match grapheme.chars().next() {
        Some('.' | '!' | '?' | '…' | '。' | '！' | '？' | '؟' | '\n') => 3.0,
        Some(',' | ';' | ':' | '，' | '、' | '；' | '：' | '،' | '؛') => 2.0,
        _ => 1.0,
    }
}
