use std::{borrow::Cow, time::Duration};

use unicode_segmentation::UnicodeSegmentation;

mod unicode_data;

use unicode_data::{CANONICAL_DECOMPOSITIONS, CASE_FOLDS, COMBINING_CLASSES};

use fret_core::{
    CollectionTopology, InputEvent, KeyCode, NodeId, OccupantId, UiTree, input::ControlKeys,
};

/// Buffered prefix navigation over the caller's ordered, eligible items.
#[derive(Debug)]
pub struct Typeahead {
    query: String,
    typed_at: Duration,
    timeout: Duration,
    start_after_current: bool,
    owner: Option<OccupantId>,
}

impl Default for Typeahead {
    fn default() -> Self {
        Self::with_timeout(Self::DEFAULT_TIMEOUT)
    }
}

impl Typeahead {
    /// Default interval between inputs in the same prefix query.
    pub const DEFAULT_TIMEOUT: Duration = Duration::from_millis(700);

    /// Starts an empty buffer with the supplied interval between inputs.
    pub const fn with_timeout(timeout: Duration) -> Self {
        Self {
            query: String::new(),
            typed_at: Duration::ZERO,
            timeout,
            start_after_current: false,
            owner: None,
        }
    }

    /// Discards the buffered query and releases its occupant association.
    pub fn clear(&mut self) {
        self.query.clear();
        self.owner = None;
    }

    /// Reports whether the buffer is still active at the injected input time.
    pub fn is_active(&self, now: Duration) -> bool {
        !self.query.is_empty()
            && now
                .checked_sub(self.typed_at)
                .is_some_and(|elapsed| elapsed < self.timeout)
    }

    /// Buffers printable or committed text, returning whether it belongs to typeahead.
    /// A standalone space only belongs to an existing query.
    pub fn push(&mut self, now: Duration, text: &str) -> bool {
        if !self.is_active(now) {
            self.query.clear();
        }
        if text.is_empty()
            || text.chars().any(char::is_control)
            || text == " " && self.query.is_empty()
        {
            return false;
        }
        let repeated = text != " "
            && single_grapheme(text)
            && single_grapheme(&self.query)
            && fold_case(&self.query) == fold_case(text);
        self.start_after_current = self.query.is_empty() || repeated;
        if !repeated {
            self.query.push_str(text);
        }
        self.typed_at = now;
        true
    }

    /// Buffers text for one live collection occupant. Recycling the owner starts a fresh query.
    pub fn push_for(
        &mut self,
        tree: &UiTree,
        owner: OccupantId,
        now: Duration,
        text: &str,
    ) -> bool {
        if !owner.is_live_in(tree) {
            return false;
        }
        if self.owner != Some(owner) {
            self.clear();
            self.owner = Some(owner);
        }
        self.push(now, text)
    }

    /// Matches live focusable items in presentation order, including unrealized keys.
    pub fn find_key<'a, K: Eq, Label: AsRef<str>>(
        &self,
        tree: &UiTree,
        topology: &'a impl CollectionTopology<K>,
        current: Option<&K>,
        mut label: impl FnMut(&K) -> Option<Label>,
    ) -> Option<&'a K> {
        if self.query.is_empty() || self.owner.is_some_and(|owner| !owner.is_live_in(tree)) {
            return None;
        }
        let start = current
            .and_then(|key| topology.presentation_index(key))
            .map_or(0, |index| index + usize::from(self.start_after_current));
        let query = fold_case(&self.query);
        let mut matches = |key: &&K| {
            topology.eligibility(key).is_focusable()
                && label(key)
                    .is_some_and(|label| fold_case(label.as_ref()).starts_with(query.as_ref()))
        };
        topology
            .presentation_order()
            .skip(start)
            .find(&mut matches)
            .or_else(|| topology.presentation_order().take(start).find(matches))
    }

    /// Finds the next case-insensitive prefix match, wrapping once. Return `None` from
    /// `label` for disabled or otherwise ineligible items.
    pub fn find<Label: AsRef<str>>(
        &self,
        len: usize,
        current: Option<usize>,
        mut label: impl FnMut(usize) -> Option<Label>,
    ) -> Option<usize> {
        if self.query.is_empty() {
            return None;
        }
        let start = current
            .filter(|&index| index < len)
            .map_or(0, |index| index + usize::from(self.start_after_current));
        let query = fold_case(&self.query);
        (start..len).chain(0..start).find(|&index| {
            label(index).is_some_and(|label| fold_case(label.as_ref()).starts_with(query.as_ref()))
        })
    }

    pub(crate) const KEYS: ControlKeys = ControlKeys::TYPEAHEAD;

    pub(crate) fn input_time(tree: &UiTree) -> Duration {
        Duration::try_from_secs_f64(tree.input_time()).unwrap_or(Duration::MAX)
    }

    pub(crate) fn input_owner(
        tree: &UiTree,
        surface: NodeId,
        event: &InputEvent,
        before: Option<NodeId>,
        target: Option<NodeId>,
    ) -> Option<NodeId> {
        if matches!(event, InputEvent::TextCommit(_)) {
            return before.filter(|&node| {
                target == Some(node)
                    && tree.window_has_focus(surface)
                    && !tree.is_text_editing(node)
            });
        }
        tree.input_control_key()
    }

    /// Resolves printable key strokes and committed text for a non-editing owner.
    pub fn input_text(event: &InputEvent, composing: bool) -> Option<&str> {
        if composing {
            return None;
        }
        match event {
            InputEvent::KeyDown { stroke, .. } if !stroke.modifiers.shortcut() => {
                match &stroke.key {
                    KeyCode::Character(text) => Some(text.as_str()),
                    KeyCode::Space => Some(" "),
                    _ => None,
                }
            }
            InputEvent::TextCommit(text) => Some(text.as_str()),
            _ => None,
        }
    }
}

fn single_grapheme(text: &str) -> bool {
    let mut graphemes = text.graphemes(true);
    graphemes.next().is_some() && graphemes.next().is_none()
}

fn fold_case(text: &str) -> Cow<'_, str> {
    if text.is_ascii() {
        return if text.bytes().any(|byte| byte.is_ascii_uppercase()) {
            Cow::Owned(text.to_ascii_lowercase())
        } else {
            Cow::Borrowed(text)
        };
    }
    // Unicode canonical caseless matching: NFD(toCasefold(NFD(text))).
    let decomposed = decompose(text.chars());
    let folded = decompose(decomposed.into_iter().flat_map(|character| {
        lookup(CASE_FOLDS, character).map_or_else(
            || Fold::Unchanged(Some(character)),
            |mapped| Fold::Mapped(mapped.chars()),
        )
    }));
    Cow::Owned(folded.into_iter().collect())
}

enum Fold {
    Unchanged(Option<char>),
    Mapped(std::str::Chars<'static>),
}

impl Iterator for Fold {
    type Item = char;

    fn next(&mut self) -> Option<char> {
        match self {
            Self::Unchanged(character) => character.take(),
            Self::Mapped(characters) => characters.next(),
        }
    }
}

fn decompose(characters: impl Iterator<Item = char>) -> Vec<char> {
    let mut output = Vec::new();
    for character in characters {
        if let Some(syllable) = (character as u32)
            .checked_sub(0xac00)
            .filter(|&index| index < 11172)
        {
            let leading = char::from_u32(0x1100 + syllable / 588);
            let vowel = char::from_u32(0x1161 + syllable % 588 / 28);
            let trailing = (syllable % 28 != 0)
                .then(|| char::from_u32(0x11a7 + syllable % 28))
                .flatten();
            output.extend([leading, vowel, trailing].into_iter().flatten());
        } else if let Some(mapped) = lookup(CANONICAL_DECOMPOSITIONS, character) {
            output.extend(mapped.chars());
        } else {
            output.push(character);
        }
    }
    let mut start = 0;
    for index in 0..output.len() {
        if combining_class(output[index]) == 0 {
            output[start..index].sort_by_key(|&character| combining_class(character));
            start = index + 1;
        }
    }
    output[start..].sort_by_key(|&character| combining_class(character));
    output
}

fn lookup(table: &[(char, &'static str)], character: char) -> Option<&'static str> {
    table
        .binary_search_by_key(&character, |&(key, _)| key)
        .ok()
        .map(|index| table[index].1)
}

fn combining_class(character: char) -> u8 {
    let index = COMBINING_CLASSES.partition_point(|&(_, end, _)| end < character);
    COMBINING_CLASSES
        .get(index)
        .filter(|&&(start, _, _)| start <= character)
        .map_or(0, |&(_, _, class)| class)
}

#[cfg(test)]
mod tests {
    use super::*;
    use fret_core::{ItemEligibility, KeyStroke, Modifiers, NodeKind};

    #[test]
    fn topology_search_skips_disabled_keys_and_retires_the_buffer_with_its_owner() {
        struct Items([&'static str; 2]);

        impl CollectionTopology<&'static str> for Items {
            fn eligibility(&self, key: &&'static str) -> ItemEligibility {
                let mut eligibility = ItemEligibility::EXISTS | ItemEligibility::VISIBLE;
                eligibility.set(ItemEligibility::FOCUSABLE, *key != "Alpine");
                eligibility
            }

            fn presentation_order<'a>(&'a self) -> impl DoubleEndedIterator<Item = &'a &'static str>
            where
                &'static str: 'a,
            {
                self.0.iter()
            }
        }

        let mut tree = UiTree::new();
        let node = tree.spawn(NodeKind::Box, Default::default());
        let old = tree.occupant_id(node).unwrap();
        let items = Items(["Alpine", "Aster"]);
        let mut matcher = Typeahead::default();
        assert!(matcher.push_for(&tree, old, Duration::ZERO, "as"));
        assert_eq!(
            matcher.find_key(&tree, &items, None, |key| Some(*key)),
            Some(&"Aster")
        );

        tree.retire_occupant(node).unwrap();
        let now = Duration::from_millis(10);
        assert_eq!(
            matcher.find_key(&tree, &items, None, |key| Some(*key)),
            None
        );
        assert!(!matcher.push_for(&tree, old, now, "t"));
        let current = tree.occupant_id(node).unwrap();
        assert!(matcher.push_for(&tree, current, now, "a"));
        assert_eq!(
            matcher.find_key(&tree, &items, None, |key| Some(*key)),
            Some(&"Aster")
        );
    }

    #[test]
    fn single_character_cycles_case_insensitively_and_skips_disabled_items() {
        let labels = [Some("Alpine"), None, Some("Aster")];
        let mut matcher = Typeahead::default();
        for (millis, text, current, expected) in [
            (0, "a", Some(0), 2),
            (100, "A", Some(2), 0),
            (200, "a", Some(0), 2),
        ] {
            assert!(matcher.push(Duration::from_millis(millis), text));
            assert_eq!(
                matcher.find(labels.len(), current, |index| labels[index]),
                Some(expected)
            );
        }
    }

    #[test]
    fn unicode_case_folding_matches_prefixes_and_cycles_equivalent_keys() {
        let labels = ["Σίγμα", "ςτοά", "Straße", "İstanbul"];
        let mut matcher = Typeahead::default();
        assert!(matcher.push(Duration::ZERO, "Σ"));
        assert_eq!(matcher.find(4, None, |index| Some(labels[index])), Some(0));
        assert!(matcher.push(Duration::from_millis(10), "ς"));
        assert_eq!(
            matcher.find(4, Some(0), |index| Some(labels[index])),
            Some(1)
        );
        matcher.clear();
        assert!(matcher.push(Duration::ZERO, "STRASSE"));
        assert_eq!(matcher.find(4, None, |index| Some(labels[index])), Some(2));
        matcher.clear();
        assert!(matcher.push(Duration::ZERO, "İS"));
        assert_eq!(matcher.find(4, None, |index| Some(labels[index])), Some(3));
    }

    #[test]
    fn canonical_composition_matches_labels_and_repeated_prefixes() {
        let labels = ["Éclair", "École"];
        let mut matcher = Typeahead::default();
        assert!(matcher.push(Duration::ZERO, "E\u{0301}"));
        assert_eq!(
            matcher.find(labels.len(), None, |index| Some(labels[index])),
            Some(0)
        );
        assert!(matcher.push(Duration::from_millis(100), "é"));
        assert_eq!(
            matcher.find(labels.len(), Some(0), |index| Some(labels[index])),
            Some(1)
        );
    }

    #[test]
    fn space_extends_a_live_query_and_the_injected_timeout_resets_it() {
        let labels = ["Foo", "Foo Bar", "Foo Baz"];
        let mut matcher = Typeahead::default();
        assert!(!matcher.push(Duration::ZERO, " "));
        assert!(matcher.push(Duration::ZERO, "FOO"));
        assert!(matcher.push(Duration::from_millis(699), " "));
        assert_eq!(
            matcher.find(labels.len(), Some(0), |index| Some(labels[index])),
            Some(1)
        );
        assert!(matcher.push(Duration::from_millis(700), "BaZ"));
        assert_eq!(
            matcher.find(labels.len(), Some(1), |index| Some(labels[index])),
            Some(2)
        );
        assert!(!matcher.push(Duration::from_millis(1400), " "));
        assert!(!matcher.push(Duration::from_millis(1401), "\n"));
        assert!(matcher.push(Duration::from_millis(1401), "a"));
        assert!(!matcher.push(Duration::ZERO, " "));
        assert_eq!(
            matcher.find(labels.len(), None, |index| Some(labels[index])),
            None
        );
    }

    #[test]
    fn text_routing_ignores_shortcuts_and_composition() {
        for modifiers in [
            Modifiers {
                ctrl: true,
                ..Default::default()
            },
            Modifiers {
                alt: true,
                ..Default::default()
            },
            Modifiers {
                meta: true,
                ..Default::default()
            },
        ] {
            for key in [KeyCode::Space, KeyCode::Character("p".into())] {
                let event = InputEvent::KeyDown {
                    stroke: KeyStroke::logical(key, modifiers),
                    repeat: false,
                };
                assert_eq!(Typeahead::input_text(&event, false), None);
            }
        }
        let preedit = InputEvent::ImePreedit {
            text: "林".into(),
            selection_utf16: None,
        };
        assert_eq!(Typeahead::input_text(&preedit, false), None);
        let commit = InputEvent::TextCommit("林".into());
        assert_eq!(Typeahead::input_text(&commit, true), None);
        assert_eq!(Typeahead::input_text(&commit, false), Some("林"));
    }
}
