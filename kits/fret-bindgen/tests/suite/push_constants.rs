use std::{
    fs,
    mem::{align_of, size_of},
    process::Command,
};

use fret_bindgen::{Generated, Options, TargetLanguage, generate};
use fret_data::parse_blueprint;
use fret_render::Color;

use super::support;

mod generated {
    include!("../fixtures/push_constants.rs");
}

use generated::push_constants::telemetry::Block;

const TELEMETRY: &str = include_str!("../fixtures/push_constants.fret");

fn telemetry(target: TargetLanguage) -> Generated {
    generate(
        &parse_blueprint(TELEMETRY).unwrap(),
        &Options {
            target,
            ..Options::default()
        },
    )
    .unwrap()
}

#[test]
fn generated_block_matches_the_verified_extern_layout_and_tracks_dirty_fields() {
    let output = telemetry(TargetLanguage::Rust);
    support::assert_fixture("push_constants.rs", &output);
    let module = parse_blueprint(TELEMETRY).unwrap().compile(&[]).unwrap();
    let bundle = support::bundle(&module);
    let descriptor = bundle.host_bus().unwrap().extern_slot(0).unwrap();
    assert_eq!(size_of::<Block>(), descriptor.byte_size as usize);
    assert_eq!(align_of::<Block>(), usize::from(descriptor.byte_align));
    assert_eq!(size_of::<Block>(), 48);
    assert_eq!(Block::ALL_DIRTY, 0b1_1111);

    let mut block = Block::default();
    let mut dirty = 0;
    let tint = Color::from_linear(0.5, 0.25, 0.0, 0.5);
    block.set_ready(true, &mut dirty);
    block.set_tint(tint, &mut dirty);
    block.set_counter(u64::MAX, &mut dirty);
    assert!(block.get_ready());
    assert_eq!(block.get_tint(), tint);
    assert_eq!(block.get_counter(), u64::MAX);
    assert_eq!(dirty, 0b111);
    dirty = 0;
    block.set_tint(tint, &mut dirty);
    block.set_ready(true, &mut dirty);
    block.set_weight(-0.0, &mut dirty);
    assert_eq!(dirty, 0b1000);
}

#[test]
fn native_blocks_only_cover_public_fixed_layout_readonly_records() {
    let source = r#"@fret(1)
struct Fixed { flag: Bool; value: Int }
struct Optional { value: Int? }
struct Text { text: String }
extern readonly fixed: Fixed
extern readonly optional: Optional
extern readonly text_values: Text
extern writable: Fixed
extern readonly secret hidden: Fixed
"#;
    let blueprint = parse_blueprint(source).unwrap();
    let output = generate(&blueprint, &Options::default()).unwrap();
    assert!(output.code.contains("pub mod fixed {"));
    for name in ["optional", "text_values", "writable", "hidden"] {
        assert!(!output.code.contains(&format!("pub mod {name} {{")));
    }
    assert!(!output.code.contains("pub hidden:"));
    assert!(output.code.contains("pub writable: SchemaPath<"));
}

#[test]
fn dirty_mask_covers_exactly_sixty_four_fields() {
    let fields: Vec<_> = (0..65).map(|id| format!("field_{id}: Int\n")).collect();
    let source = format!(
        "@fret(1)\nstruct Fits {{\n{}}}\nstruct TooWide {{\n{}}}\nextern readonly fits: Fits\nextern readonly too_wide: TooWide\n",
        fields[..64].concat(),
        fields.concat()
    );
    let output = generate(&parse_blueprint(&source).unwrap(), &Options::default()).unwrap();
    assert!(
        output
            .code
            .contains("pub const ALL_DIRTY: u64 = 18446744073709551615;")
    );
    assert!(output.code.contains("*dirty |= 0x8000000000000000;"));
    assert!(!output.code.contains("pub mod too_wide"));
}

const OFFSETS: &[(&str, usize)] = &[
    ("ready", 0),
    ("counter", 8),
    ("tint", 16),
    ("weight", 32),
    ("value", 40),
];

#[test]
fn c99_and_cpp20_headers_match_the_rust_layout_and_all_hash_bytes() {
    let directory = tempfile::tempdir().unwrap();
    for (target, compiler, extension, standard) in [
        (TargetLanguage::C99, "cc", "c", "-std=c99"),
        (TargetLanguage::Cpp20, "c++", "cpp", "-std=c++20"),
    ] {
        let expected = telemetry(target);
        fs::write(directory.path().join("schema.h"), expected.code).unwrap();
        let mut source = String::from("#include \"schema.h\"\nint main(void) {\n");
        for (name, offset) in OFFSETS {
            source.push_str(&format!(
                "  if (offsetof(FretTelemetry, field_{name}) != {offset}) return 1;\n"
            ));
        }
        for (index, byte) in generated::HOST_SCHEMA_HASH.iter().enumerate() {
            source.push_str(&format!(
                "  if (FretBindingSchema[{index}] != {byte}) return 2;\n"
            ));
        }
        let port = &generated::ENTRY_PORTS[0];
        source.push_str(&format!(
            "  if (FretEntryPortCount != 1 || sizeof(FretEntryPortDesc) != 32 || offsetof(FretEntryPortDesc, port_id) != 26) return 3;\n  if (FretEntryPorts[0].comp_name_hash != {}ULL || FretEntryPorts[0].port_name_hash != {}ULL || FretEntryPorts[0].type_layout_hash != {}ULL || FretEntryPorts[0].port_kind != 0 || FretEntryPorts[0].flags != 3 || FretEntryPorts[0].port_id != {} || FretEntryPorts[0].reserved != 0) return 4;\n",
            port.entry_hash, port.name_hash, port.type_layout_hash, port.id,
        ));
        source.push_str("  return sizeof(FretTelemetry) != 48;\n}\n");
        let input = directory.path().join(format!("fixture.{extension}"));
        let output = directory.path().join("verify");
        fs::write(&input, source).unwrap();
        let status = Command::new(compiler)
            .args([standard, "-Wall", "-Werror"])
            .arg(input)
            .arg("-o")
            .arg(&output)
            .output();
        match status {
            Ok(status) => assert!(
                status.status.success(),
                "{}",
                String::from_utf8_lossy(&status.stderr)
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                eprintln!(
                    "Cannot execute {compiler}; checking its emitted layout assertions instead"
                );
                let output = fs::read_to_string(directory.path().join("schema.h")).unwrap();
                assert!(output.contains("sizeof(FretTelemetry) == 48"));
                assert!(output.contains("offsetof(FretTelemetry, field_tint) == 16"));
                assert!(output.contains("FretBindingSchema[16]"));
                assert!(output.contains("FretEntryPortCount = 1"));
                assert!(output.contains("uint16_t port_id;"));
                continue;
            }
            Err(error) => panic!("could not start {compiler}: {error}"),
        }
        assert!(Command::new(output).status().unwrap().success());
    }
}

#[test]
fn csharp_schema_uses_explicit_offsets_abi_widths_and_the_full_hash() {
    let code = telemetry(TargetLanguage::CSharp).code;
    assert!(code.contains("LayoutKind.Explicit, Size = 48"));
    assert!(code.contains("public const int AbiAlignment = 8;"));
    assert!(code.contains("[FieldOffset(0)] public byte field_ready;"));
    assert!(code.contains("[FieldOffset(16)] public Vec4 field_tint;"));
    assert!(code.contains("[FieldOffset(40)] public long field_value;"));
    let bytes = generated::HOST_SCHEMA_HASH
        .map(|byte| format!("0x{byte:02x}"))
        .join(", ");
    assert!(code.contains(&bytes));
    assert!(code.contains("ReadOnlySpan<FretEntryPortDesc> EntryPorts"));
    assert!(code.contains("[FieldOffset(26)] public ushort PortId;"));
    assert!(code.contains("PortKind = 0, Flags = 3, PortId = 0"));
    assert_eq!(Block::OFFSET_READY, OFFSETS[0].1);
    assert_eq!(Block::OFFSET_COUNTER, OFFSETS[1].1);
    assert_eq!(Block::OFFSET_TINT, OFFSETS[2].1);
    assert_eq!(Block::OFFSET_WEIGHT, OFFSETS[3].1);
    assert_eq!(Block::OFFSET_VALUE, OFFSETS[4].1);
}
