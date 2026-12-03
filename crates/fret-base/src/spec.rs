use fret_data::{
    SandboxTags,
    patch::CustomTagSpec,
    schema::{PartSpec, PropSpec},
};

pub use fret_data::schema::{ControlPortSpec, PartId, PartPlacement, PortKind, ProjectionSpec};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ControlKind {
    Toggle,
    Tabs,
    DragNumber,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartCardinality {
    ZeroOrOne,
    One,
    ZeroOrMore,
    OneOrMore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ControlPartSpec {
    pub name: &'static str,
    pub cardinality: PartCardinality,
    pub placement: PartPlacement,
    pub required_when: Option<&'static str>,
}

impl ControlPartSpec {
    pub const fn new(name: &'static str, cardinality: PartCardinality) -> Self {
        Self {
            name,
            cardinality,
            placement: PartPlacement::Descendant,
            required_when: None,
        }
    }

    pub const fn id(self) -> PartId {
        PartId(self.name)
    }

    pub const fn to_part_spec(self) -> PartSpec {
        let mut part = PartSpec::at_least(
            self.name,
            match self.cardinality {
                PartCardinality::ZeroOrOne | PartCardinality::ZeroOrMore => 0,
                PartCardinality::One | PartCardinality::OneOrMore => 1,
            },
        )
        .with_placement(self.placement);
        part.required_when = self.required_when;
        if matches!(
            self.cardinality,
            PartCardinality::ZeroOrOne | PartCardinality::One
        ) {
            part = part.with_max_count(1);
        }
        part
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ControlSpec {
    pub tag: &'static str,
    pub kind: ControlKind,
    pub sandbox_tag: SandboxTags,
    pub parts: &'static [ControlPartSpec],
    pub ports: &'static [ControlPortSpec],
    pub projections: &'static [ProjectionSpec],
    pub(crate) schema_parts: &'static [PartSpec],
    pub(crate) properties: &'static [PropSpec],
}

impl ControlSpec {
    pub const fn to_custom_tag_spec(&self) -> CustomTagSpec {
        CustomTagSpec::new(self.tag, &[])
            .with_sandbox_tag(self.sandbox_tag)
            .with_parts(self.schema_parts)
            .with_properties(self.properties)
            .with_control_metadata(self.ports, self.projections)
    }

    pub(crate) const fn value_port(&self) -> ControlPortSpec {
        self.ports[0]
    }
}
