use std::fmt::Write;

use fret_data::{
    BlueprintNode, PropExpr, UiValue, ValueKind,
    schema::{Members, Type, TypeGraph},
};

use crate::{
    Name, RustEdition, default_identifier,
    symbol_index::{Offsets, record},
    types::scalar_rust,
};

#[derive(Debug)]
pub(super) struct Block {
    fields: Vec<Field>,
    size: usize,
    alignment: usize,
}

#[derive(Debug)]
struct Field {
    ident: String,
    kind: ValueKind,
    offset: usize,
    size: usize,
}

impl Block {
    pub fn for_extern(
        node: &BlueprintNode,
        graph: &TypeGraph,
        edition: RustEdition,
    ) -> Option<Self> {
        if !node
            .prop("read-only")
            .is_some_and(|entry| matches!(entry.value, PropExpr::Literal(UiValue::Bool(true))))
            || node.prop("@secret").is_some()
            || node.prop("@codec").is_some()
        {
            return None;
        }
        let id = graph.declaration_type(node.span)?;
        let (_, Members::Struct(members)) = graph.nominal_type(id)? else {
            return None;
        };
        if !(1..=u64::BITS as usize).contains(&members.len()) {
            return None;
        }
        let mut fields = Vec::with_capacity(members.len());
        let mut end = 0_usize;
        let mut alignment = 4;
        for (name, id, required) in members {
            // The standard host codec can omit defaulted fields. A block has no
            // presence bits and therefore requires a value for every field.
            if !required {
                return None;
            }
            let Type::Scalar(scalar, kind) = graph.get_type(*id)? else {
                return None;
            };
            let (size, align) = match kind {
                ValueKind::Bool => (4, 4),
                ValueKind::I64 if matches!(scalar.as_str(), "Int" | "I64") => (8, 8),
                ValueKind::F64 | ValueKind::U64 | ValueKind::Vec2 => (8, 8),
                ValueKind::Vec3 => (12, 16),
                ValueKind::Vec4 | ValueKind::Color => (16, 16),
                _ => return None,
            };
            let offset = end.next_multiple_of(align);
            fields.push(Field {
                ident: default_identifier(name, edition),
                kind: *kind,
                offset,
                size,
            });
            end = offset + size;
            alignment = alignment.max(align);
        }
        Some(Self {
            fields,
            size: end.next_multiple_of(alignment),
            alignment,
        })
    }

    pub fn signature(&self, module: &str) -> String {
        format!("push_constants::{module}::Block {self:?}")
    }

    pub fn render(&self, out: &mut String, name: &Name, offsets: &mut Offsets) {
        let module = &name.ident;
        let alignment = self.alignment;
        let _ = writeln!(
            out,
            r#"    pub mod {module} {{
        /// Host values in authored field order. Setters update the caller's dirty mask.
        #[repr(C, align({alignment}))]
        #[derive(::core::fmt::Debug, ::core::clone::Clone, ::core::marker::Copy, ::core::default::Default)]"#,
        );
        record(out, offsets, &name.origins, "Block");
        out.push_str("        pub struct Block {\n");
        // Give alignment gaps and tail padding initialized byte storage.
        let mut end = 0;
        for field in &self.fields {
            padding(out, end, field.offset);
            let _ = writeln!(out, "            {}: {},", field.ident, field.storage());
            end = field.offset + field.size;
        }
        padding(out, end, self.size);
        let all_dirty = u64::MAX >> (u64::BITS as usize - self.fields.len());
        let _ = writeln!(
            out,
            r#"        }}

        impl Block {{
            /// Marks every authored field for an initial upload.
            pub const ALL_DIRTY: u64 = {all_dirty};"#,
        );
        for (bit, field) in self.fields.iter().enumerate() {
            field.render(out, bit);
        }
        out.push_str("        }\n    }\n");
    }
}

fn padding(out: &mut String, end: usize, next: usize) {
    if end < next {
        let _ = writeln!(out, "            __pad_{end}: [u8; {}],", next - end);
    }
}

impl Field {
    fn storage(&self) -> &'static str {
        match self.kind {
            ValueKind::Bool => "::core::primitive::u32",
            ValueKind::Color => scalar_rust(ValueKind::Vec4),
            kind => scalar_rust(kind),
        }
    }

    fn render(&self, out: &mut String, bit: usize) {
        let ident = &self.ident;
        let ty = scalar_rust(self.kind);
        let stored = format!("self.{ident}");
        let get = match self.kind {
            ValueKind::Bool => format!("{stored} != 0"),
            ValueKind::Color => format!(
                "let [red, green, blue, alpha] = {stored};\n                ::fret_render::Color::from_linear(red, green, blue, alpha)"
            ),
            _ => stored.clone(),
        };
        let convert = match self.kind {
            ValueKind::Bool => "                let value = ::core::primitive::u32::from(value);\n",
            ValueKind::Color => "                let value = value.to_array();\n",
            _ => "",
        };
        let changed = match self.kind {
            ValueKind::F64 => format!("{stored}.to_bits() != value.to_bits()"),
            ValueKind::Vec2 | ValueKind::Vec3 | ValueKind::Vec4 | ValueKind::Color => format!(
                "{stored}.map(::core::primitive::f32::to_bits) != value.map(::core::primitive::f32::to_bits)"
            ),
            _ => format!("{stored} != value"),
        };
        let mask = 1_u64 << bit;
        let _ = writeln!(
            out,
            r#"
            pub fn get_{ident}(&self) -> {ty} {{
                {get}
            }}

            pub fn set_{ident}(&mut self, value: {ty}, dirty: &mut u64) {{
{convert}                if {changed} {{
                    {stored} = value;
                    *dirty |= {mask:#x};
                }}
            }}"#,
        );
    }
}
