use std::{collections::BTreeMap, fmt::Write};

use fret_data::{
    BlueprintNode, PropExpr, UiValue, ValueKind,
    schema::{Members, Type, TypeGraph},
};

use crate::{
    Error, Name, RustEdition, SchemaHash, TargetLanguage, default_identifier,
    paths::PathHandle,
    symbol_index::{Offsets, record},
    type_identifier,
    types::scalar_rust,
    unique,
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
        target: TargetLanguage,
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
        if members.is_empty()
            || target == TargetLanguage::Rust && members.len() > u64::BITS as usize
        {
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

pub(super) fn render_native(
    paths: &[PathHandle],
    module: Option<&str>,
    hash: SchemaHash,
    target: TargetLanguage,
) -> Result<String, Error> {
    use TargetLanguage::*;

    let prefix = module.map_or_else(
        || "Fret".to_owned(),
        |name| format!("Fret{}", type_identifier(name)),
    );
    let guard = format!(
        "{}_SCHEMA_{hash:016X}",
        module.map_or_else(
            || "FRET".to_owned(),
            |name| format!("FRET_{}", name.to_ascii_uppercase())
        )
    );
    let schema = format!("{prefix}BindingSchema");
    let mut names = BTreeMap::from([(schema.clone(), "generated schema hash".to_owned())]);
    let mut out = String::from("// Generated by fret-bindgen.\n\n");
    match target {
        C99 => {
            let _ = write!(
                out,
                "#ifndef {guard}\n#define {guard}\n\n#include <stddef.h>\n#include <stdint.h>\n\n#define {guard}_HASH UINT64_C(0x{hash:016x})\n\n"
            );
            out.push_str(C99_ALIGN);
        }
        Cpp20 => {
            let _ = write!(
                out,
                "#ifndef {guard}\n#define {guard}\n\n#include <cstddef>\n#include <cstdint>\n\ninline constexpr std::uint64_t {schema} = 0x{hash:016x}ULL;\n"
            );
        }
        CSharp => {
            let _ = write!(
                out,
                "using System.Runtime.InteropServices;\n\npublic static class {schema}\n{{\n    public const ulong Hash = 0x{hash:016x}UL;\n}}\n"
            );
        }
        Rust => unreachable!("native POD target"),
    }
    for path in paths {
        let Some(block) = &path.push_constants else {
            continue;
        };
        let name = format!("{prefix}{}", type_identifier(&path.name.ident));
        unique(&mut names, "POD type", &path.base, &name)?;
        match target {
            C99 | Cpp20 => block.render_c(&mut out, &name, target == Cpp20),
            CSharp => block.render_csharp(&mut out, &name),
            Rust => unreachable!("native POD target"),
        }
    }
    if target == C99 {
        out.push_str("\n#undef FRET_BINDGEN_ALIGN\n");
    }
    if matches!(target, C99 | Cpp20) {
        let _ = writeln!(out, "\n#endif /* {guard} */");
    }
    Ok(out)
}

const C99_ALIGN: &str = "\
#if defined(_MSC_VER)\n\
#define FRET_BINDGEN_ALIGN(n) __declspec(align(n))\n\
#elif defined(__GNUC__) || defined(__clang__)\n\
#define FRET_BINDGEN_ALIGN(n) __attribute__((aligned(n)))\n\
#else\n\
#error A compiler with struct alignment attributes is required\n\
#endif\n";

impl Block {
    fn render_c(&self, out: &mut String, name: &str, cpp: bool) {
        let alignment = self.alignment;
        let size = self.size;
        let namespace = if cpp { "std::" } else { "" };
        if cpp {
            let _ = writeln!(out, "\nstruct alignas({alignment}) {name} {{");
        } else {
            let _ = writeln!(
                out,
                "\ntypedef struct FRET_BINDGEN_ALIGN({alignment}) {name} {{"
            );
        }
        let mut end = 0;
        for field in &self.fields {
            c_padding(out, namespace, end, field.offset);
            let ident = &field.ident;
            let ty = match field.kind {
                ValueKind::Bool => "uint32_t",
                ValueKind::I64 => "int64_t",
                ValueKind::U64 => "uint64_t",
                ValueKind::F64 => "double",
                ValueKind::Vec2 | ValueKind::Vec3 | ValueKind::Vec4 | ValueKind::Color => "float",
                _ => unreachable!("POD field"),
            };
            if let Some(channels) = field.channels() {
                let _ = writeln!(out, "    {ty} field_{ident}[{channels}];");
            } else {
                let ns = if field.kind == ValueKind::F64 {
                    ""
                } else {
                    namespace
                };
                let _ = writeln!(out, "    {ns}{ty} field_{ident};");
            }
            end = field.offset + field.size;
        }
        c_padding(out, namespace, end, size);
        if cpp {
            let _ = writeln!(
                out,
                "}};\nstatic_assert(sizeof({name}) == {size} && alignof({name}) == {alignment});"
            );
            for field in &self.fields {
                let _ = writeln!(
                    out,
                    "static_assert(offsetof({name}, field_{}) == {});",
                    field.ident, field.offset
                );
            }
        } else {
            let _ = writeln!(
                out,
                "}} {name};\ntypedef char {name}_size_check[(sizeof({name}) == {size}) ? 1 : -1];"
            );
            let _ = writeln!(
                out,
                "struct {name}_align_probe {{ char lead; {name} value; }};\ntypedef char {name}_align_check[(offsetof(struct {name}_align_probe, value) == {alignment}) ? 1 : -1];"
            );
            for field in &self.fields {
                let _ = writeln!(
                    out,
                    "typedef char {name}_offset_{}[(offsetof({name}, field_{}) == {}) ? 1 : -1];",
                    field.ident, field.ident, field.offset
                );
            }
        }
    }

    fn render_csharp(&self, out: &mut String, name: &str) {
        let alignment = self.alignment;
        let size = self.size;
        let _ = writeln!(
            out,
            "\n[StructLayout(LayoutKind.Explicit, Size = {size})]\npublic struct {name}\n{{\n    // Use this alignment when passing an address to native code.\n    public const int AbiAlignment = {alignment};"
        );
        let mut vectors = [false; 5];
        for field in &self.fields {
            let ident = &field.ident;
            let offset = field.offset;
            let ty = match field.kind {
                ValueKind::Bool => "uint",
                ValueKind::I64 => "long",
                ValueKind::U64 => "ulong",
                ValueKind::F64 => "double",
                _ => {
                    let channels = field.channels().expect("POD vector");
                    vectors[channels] = true;
                    ["", "", "Vec2", "Vec3", "Vec4"][channels]
                }
            };
            let _ = writeln!(
                out,
                "    [FieldOffset({offset})] public {ty} field_{ident};"
            );
        }
        for (width, _) in vectors.into_iter().enumerate().filter(|(_, used)| *used) {
            let _ = writeln!(
                out,
                "\n    [StructLayout(LayoutKind.Sequential)]\n    public struct Vec{width}\n    {{"
            );
            for channel in &['X', 'Y', 'Z', 'W'][..width] {
                let _ = writeln!(out, "        public float {channel};");
            }
            out.push_str("    }\n");
        }
        out.push_str("}\n");
    }
}

fn c_padding(out: &mut String, namespace: &str, end: usize, next: usize) {
    if end < next {
        let _ = writeln!(out, "    {namespace}uint8_t padding_{end}[{}];", next - end);
    }
}

impl Field {
    fn channels(&self) -> Option<usize> {
        match self.kind {
            ValueKind::Vec2 => Some(2),
            ValueKind::Vec3 => Some(3),
            ValueKind::Vec4 | ValueKind::Color => Some(4),
            _ => None,
        }
    }
}
