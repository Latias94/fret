//! The 12 canonical orthogonal widget primitives (`ADR-0006`, completed in `P3-U2`).

/// The 12 canonical orthogonal widget primitives supported by Fret.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WidgetKind {
    Box,
    Text,
    Sprite,
    Button,
    TextInput,
    ScrollView,
    DragNumber,
    Toggle,
    Dropdown,
    TreeView,
    Tabs,
    Viewport,
}

impl WidgetKind {
    pub const ALL: [Self; 12] = [
        Self::Box,
        Self::Text,
        Self::Sprite,
        Self::Button,
        Self::TextInput,
        Self::ScrollView,
        Self::DragNumber,
        Self::Toggle,
        Self::Dropdown,
        Self::TreeView,
        Self::Tabs,
        Self::Viewport,
    ];
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_primitives_remain_capped_at_twelve() {
        assert_eq!(WidgetKind::ALL.len(), 12);
    }
}
