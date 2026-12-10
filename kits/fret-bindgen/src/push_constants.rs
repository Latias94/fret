use std::{collections::BTreeMap, fmt::Write};

use fret_data::{ValueKind, patch::CompiledModule};

use crate::{
    EntryPort, Error, HostSchemaHash, Name, RustEdition, TargetLanguage, default_identifier,
    host_bus::ExternLayout,
    paths::PathHandle,
    symbol_index::{Offsets, record},
    type_identifier,
    types::{Codecs, scalar_rust},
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
        compiled: &CompiledModule,
        id: u16,
        layout: &ExternLayout,
        codecs: &Codecs<'_>,
        edition: RustEdition,
    ) -> Result<Option<Self>, Error> {
        if !layout.readonly {
            return Ok(None);
        }
        let Some(view) = compiled.bundle_host_type(id) else {
            return Err(Error::InvalidHostMetadata("extern"));
        };
        let Some((members, false)) = view.fields().filter(|_| view.nonnull.is_none()) else {
            return Ok(None);
        };
        if members.is_empty() || members.len() > u64::BITS as usize {
            return Ok(None);
        }
        let mut fields = Vec::with_capacity(members.len());
        let mut end = 0_usize;
        let mut alignment = 1;
        let mut names = BTreeMap::new();
        for (name, id) in members {
            let Some(id) = id else {
                return Err(Error::InvalidHostMetadata("extern field"));
            };
            let Some(kind) = codecs.scalar_kind(*id) else {
                return Ok(None);
            };
            let (size, align) = match kind {
                ValueKind::Bool => (1, 1),
                ValueKind::F64 | ValueKind::I64 => (8, 8),
                ValueKind::U64 if *id == 2 => (8, 8),
                ValueKind::Color => (16, 4),
                _ => return Ok(None),
            };
            let offset = end.next_multiple_of(align);
            let ident = default_identifier(name, edition);
            unique(&mut names, "POD field", name, &ident)?;
            fields.push(Field {
                ident,
                kind,
                offset,
                size,
            });
            end = offset + size;
            alignment = alignment.max(align);
        }
        let size = end.next_multiple_of(alignment);
        if size != layout.size as usize || alignment != usize::from(layout.align) {
            return Err(Error::InvalidHostMetadata("extern layout"));
        }
        Ok(Some(Self {
            fields,
            size,
            alignment,
        }))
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
            ValueKind::Bool => "::core::primitive::u8",
            ValueKind::Color => "[::core::primitive::f32; 4]",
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
                "let [red, green, blue, alpha] = {stored};\n                if alpha == 0.0 {{ ::fret_render::Color::TRANSPARENT }} else {{ ::fret_render::Color::from_linear(red / alpha, green / alpha, blue / alpha, alpha) }}"
            ),
            _ => stored.clone(),
        };
        let convert = match self.kind {
            ValueKind::Bool => "                let value = ::core::primitive::u8::from(value);\n",
            ValueKind::Color => {
                "                let [red, green, blue, alpha] = value.to_array();\n                let value = [red * alpha, green * alpha, blue * alpha, alpha];\n"
            }
            _ => "",
        };
        let changed = match self.kind {
            ValueKind::F64 => format!("{stored}.to_bits() != value.to_bits()"),
            ValueKind::Color => format!(
                "{stored}.map(::core::primitive::f32::to_bits) != value.map(::core::primitive::f32::to_bits)"
            ),
            _ => format!("{stored} != value"),
        };
        let mask = 1_u64 << bit;
        let _ = writeln!(
            out,
            r#"
            pub const OFFSET_{upper}: usize = ::core::mem::offset_of!(Self, {ident});

            pub fn get_{ident}(&self) -> {ty} {{
                {get}
            }}

            pub fn set_{ident}(&mut self, value: {ty}, dirty: &mut u64) {{
{convert}                if {changed} {{
                    {stored} = value;
                    *dirty |= {mask:#x};
                }}
            }}"#,
            upper = ident.to_ascii_uppercase(),
        );
    }
}

pub(super) fn render_native(
    paths: &[PathHandle],
    module: Option<&str>,
    hash: HostSchemaHash,
    ports: &[EntryPort],
    target: TargetLanguage,
) -> Result<String, Error> {
    use TargetLanguage::*;

    let prefix = module.map_or_else(
        || "Fret".to_owned(),
        |name| format!("Fret{}", type_identifier(name)),
    );
    let hex = hash.map(|byte| format!("{byte:02X}")).concat();
    let bytes = hash.map(|byte| format!("0x{byte:02x}")).join(", ");
    let guard = format!(
        "{}_SCHEMA_{hex}",
        module.map_or_else(
            || "FRET".to_owned(),
            |name| format!("FRET_{}", name.to_ascii_uppercase())
        )
    );
    let schema = format!("{prefix}BindingSchema");
    let port_type = format!("{prefix}EntryPortDesc");
    let port_array = format!("{prefix}EntryPorts");
    let port_count = format!("{prefix}EntryPortCount");
    let mut names = BTreeMap::from([
        (schema.clone(), "generated schema hash".to_owned()),
        (port_type.clone(), "generated entry port type".to_owned()),
    ]);
    let mut out = String::from("// Generated by fret-bindgen.\n\n");
    match target {
        C99 => {
            let _ = write!(
                out,
                "#ifndef {guard}\n#define {guard}\n\n#include <stddef.h>\n#include <stdint.h>\n\nstatic const uint8_t {schema}[16] = {{ {bytes} }};\n\n"
            );
            out.push_str(C99_ALIGN);
        }
        Cpp20 => {
            let _ = write!(
                out,
                "#ifndef {guard}\n#define {guard}\n\n#include <cstddef>\n#include <cstdint>\n\ninline constexpr std::uint8_t {schema}[16] = {{ {bytes} }};\n"
            );
        }
        CSharp => {
            let _ = write!(
                out,
                "using System.Runtime.InteropServices;\n\npublic static class {schema}\n{{\n    private static readonly byte[] hash = {{ {bytes} }};\n    public static System.ReadOnlySpan<byte> Hash => hash;\n"
            );
            render_csharp_ports(&mut out, &port_type, ports);
        }
        Rust => unreachable!("native POD target"),
    }
    if matches!(target, C99 | Cpp20) {
        names.insert(port_array.clone(), "generated entry port table".to_owned());
        names.insert(port_count.clone(), "generated entry port count".to_owned());
        render_c_ports(
            &mut out,
            &port_type,
            &port_array,
            &port_count,
            ports,
            target == Cpp20,
        );
    }
    for path in paths {
        let Some(block) = &path.push_constants else {
            continue;
        };
        let name = format!("{prefix}{}", type_identifier(&path.name.ident));
        unique(&mut names, "POD type", &path.name.source, &name)?;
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

fn render_c_ports(
    out: &mut String,
    ty: &str,
    array: &str,
    count: &str,
    ports: &[EntryPort],
    cpp: bool,
) {
    let ns = if cpp { "std::" } else { "" };
    let _ = writeln!(
        out,
        "\ntypedef struct {ty} {{\n    {ns}uint64_t comp_name_hash;\n    {ns}uint64_t port_name_hash;\n    {ns}uint64_t type_layout_hash;\n    {ns}uint8_t port_kind;\n    {ns}uint8_t flags;\n    {ns}uint16_t port_id;\n    {ns}uint32_t reserved;\n}} {ty};\nenum {{ {count} = {} }};",
        ports.len(),
    );
    if ports.is_empty() {
        return;
    }
    let qualifier = if cpp {
        "inline constexpr"
    } else {
        "static const"
    };
    let _ = writeln!(out, "{qualifier} {ty} {array}[{count}] = {{");
    for port in ports {
        let _ = writeln!(
            out,
            "    {{ 0x{:016x}ULL, 0x{:016x}ULL, 0x{:016x}ULL, {}, {}, {}, 0 }},",
            port.entry_hash,
            port.name_hash,
            port.type_layout_hash,
            port.kind as u8,
            port.flags(),
            port.id,
        );
    }
    out.push_str("};\n");
}

fn render_csharp_ports(out: &mut String, ty: &str, ports: &[EntryPort]) {
    let _ = writeln!(out, "    private static readonly {ty}[] ports = {{");
    for port in ports {
        let _ = writeln!(
            out,
            "        new {ty} {{ CompNameHash = 0x{:016x}UL, PortNameHash = 0x{:016x}UL, TypeLayoutHash = 0x{:016x}UL, PortKind = {}, Flags = {}, PortId = {} }},",
            port.entry_hash,
            port.name_hash,
            port.type_layout_hash,
            port.kind as u8,
            port.flags(),
            port.id,
        );
    }
    let _ = writeln!(
        out,
        "    }};\n    public static System.ReadOnlySpan<{ty}> EntryPorts => ports;\n}}\n\n[StructLayout(LayoutKind.Explicit, Size = 32)]\npublic struct {ty}\n{{\n    [FieldOffset(0)] public ulong CompNameHash;\n    [FieldOffset(8)] public ulong PortNameHash;\n    [FieldOffset(16)] public ulong TypeLayoutHash;\n    [FieldOffset(24)] public byte PortKind;\n    [FieldOffset(25)] public byte Flags;\n    [FieldOffset(26)] public ushort PortId;\n    [FieldOffset(28)] public uint Reserved;\n}}"
    );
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
                ValueKind::Bool => "uint8_t",
                ValueKind::I64 => "int64_t",
                ValueKind::U64 => "uint64_t",
                ValueKind::F64 => "double",
                ValueKind::Color => "float",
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
                ValueKind::Bool => "byte",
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
            ValueKind::Color => Some(4),
            _ => None,
        }
    }
}
