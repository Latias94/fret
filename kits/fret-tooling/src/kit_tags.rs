use fret_core::{PseudoState, semantics::SemanticsRole};
use fret_data::{
    patch::CustomTagSpec,
    schema::{ControlMetadata, PartId, PartSpec, ProjectionSpec},
};

// These registrations contain only authoring metadata. The asset catalog tests
// compare them with the runtime registrations of the optional kits.
pub(super) const TAGS: &[CustomTagSpec] = &[
    CustomTagSpec::new("graph_canvas", &[])
        .with_parts(&[])
        .with_control_metadata(
            &[],
            &[ProjectionSpec {
                part: None,
                role: SemanticsRole::Group,
                pseudo_states: PseudoState::empty(),
                state_attrs: &[
                    "data-graph-lod",
                    "data-graph-selection",
                    "data-graph-port-hover",
                    "data-graph-connection",
                    "data-graph-active-descendant",
                    "data-graph-active-port",
                ],
            }],
        )
        .with_projected_contract("fret-graph", 1),
    CustomTagSpec::new("timeline_dope_sheet", &[]).with_projected_contract("fret-timeline", 1),
    CustomTagSpec::new("timeline_curve_editor", &[]).with_projected_contract("fret-timeline", 1),
    CustomTagSpec::new("timeline_panes", &[]).with_projected_contract("fret-timeline", 1),
    CustomTagSpec::new("game_resource_bar", &[])
        .with_parts(&[
            PartSpec::required("current").with_max_count(1),
            PartSpec::required("ghost_trail").with_max_count(1),
            PartSpec::required("preview").with_max_count(1),
            PartSpec::required("shield").with_max_count(1),
        ])
        .with_control_metadata(
            &[],
            &[ProjectionSpec {
                part: None,
                role: SemanticsRole::ProgressIndicator,
                pseudo_states: PseudoState::empty(),
                state_attrs: &[],
            }],
        )
        .with_projected_contract("fret-game", 1),
    slotted_game_tag("game_compass_tape"),
    slotted_game_tag("game_threat_ring"),
    slotted_game_tag("game_damage_numbers"),
    slotted_game_tag("game_combat_feed"),
    slotted_game_tag("game_world_markers"),
];

const fn slotted_game_tag(tag: &'static str) -> CustomTagSpec {
    const PARTS: &[PartSpec] = &[PartSpec::optional("slot")];
    CustomTagSpec::new(tag, &[])
        .with_parts(PARTS)
        .with_control_behavior(ControlMetadata {
            keyed_parts: &[PartId("slot")],
            ..ControlMetadata::EMPTY
        })
        .with_projected_contract("fret-game", 1)
}
