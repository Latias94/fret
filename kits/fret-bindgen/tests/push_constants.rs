use std::mem::{align_of, offset_of, size_of};

use fret_bindgen::{Options, generate};
use fret_data::parse_blueprint;

include!("fixtures/push_constants.rs");

#[test]
fn generated_block_has_natural_offsets_and_an_independent_dirty_mask() {
    let source = r#"@fret(1)
struct Telemetry {
    ready: Bool
    counter: u64
    uv: Vec2
    position: Vec3
    active: Bool
    tint: Color
    weight: Number
    rotation: Vec4
    armed: Bool
}
extern readonly sample: Telemetry = "hud.sample"
"#;
    let generated = generate(&parse_blueprint(source).unwrap(), &Options::default()).unwrap();
    let fixture = include_str!("fixtures/push_constants.rs")
        .lines()
        .map(|line| {
            if line.is_empty() {
                "\n".to_owned()
            } else {
                format!("        {line}\n")
            }
        })
        .collect::<String>();
    assert!(generated.code.contains(&fixture), "{}", generated.code);
    assert!(generated.code.contains("pub hud_sample: ReadSchemaPath<"));

    assert_eq!(align_of::<Block>(), 16);
    assert_eq!(size_of::<Block>(), 112);
    assert_eq!(offset_of!(Block, ready), 0);
    assert_eq!(offset_of!(Block, counter), 8);
    assert_eq!(offset_of!(Block, uv), 16);
    assert_eq!(offset_of!(Block, position), 32);
    assert_eq!(offset_of!(Block, active), 44);
    assert_eq!(offset_of!(Block, tint), 48);
    assert_eq!(offset_of!(Block, weight), 64);
    assert_eq!(offset_of!(Block, rotation), 80);
    assert_eq!(offset_of!(Block, armed), 96);
    assert_eq!(Block::ALL_DIRTY, 0x1ff);

    let mut block = Block::default();
    let mut dirty = 0;
    block.set_active(false, &mut dirty);
    assert_eq!(dirty, 0);
    block.set_ready(true, &mut dirty);
    block.set_counter(u64::MAX, &mut dirty);
    block.set_position([1.0, 2.0, 3.0], &mut dirty);
    block.set_tint(
        fret_render::Color::from_linear(2.0, 0.5, 0.25, 1.0),
        &mut dirty,
    );
    assert_eq!(dirty, 0b10_1011);
    assert!(block.get_ready());
    assert_eq!(block.get_counter(), u64::MAX);
    assert_eq!(block.get_position(), [1.0, 2.0, 3.0]);
    assert_eq!(block.get_tint().to_array(), [2.0, 0.5, 0.25, 1.0]);

    let mut dirty = 0;
    block.set_counter(u64::MAX, &mut dirty);
    block.set_position([1.0, 2.0, 3.0], &mut dirty);
    assert_eq!(dirty, 0);
    block.set_weight(-0.0, &mut dirty);
    assert_eq!(dirty, 1 << 6);
    assert_eq!(block.get_weight().to_bits(), (-0.0_f64).to_bits());
}

#[test]
fn only_closed_public_readonly_record_shapes_have_blocks() {
    let source = r#"@fret(1)
struct Fixed<T> { value: T }
struct Flags { enabled: Bool }
type Reading = Number
type Sample = Fixed<Reading>
struct Maybe { value: Int? }
struct Defaulted { value: Int = 1 }
struct Nested { value: Sample }
struct Capability { value: Material }
enum Mode { Ready }
extern readonly fixed: Sample
extern readonly flags: Flags
extern writable: Sample
extern readonly secret hidden: Sample
extern readonly maybe_record: Sample?
extern readonly maybe_field: Maybe
extern readonly defaulted: Defaulted
extern readonly nested: Nested
extern readonly text_record: Fixed<String>
extern readonly list_record: Fixed<List<Int>>
extern readonly material_record: Capability
extern readonly mode: Mode
extern readonly vector: Vec3
"#;
    let generated = generate(&parse_blueprint(source).unwrap(), &Options::default()).unwrap();
    let blocks = generated
        .code
        .split_once("pub mod push_constants {")
        .unwrap()
        .1;
    let blocks = blocks
        .lines()
        .filter_map(|line| line.strip_prefix("    pub mod "))
        .collect::<Vec<_>>();
    assert_eq!(blocks, ["fixed {", "flags {"]);
    assert!(generated.code.contains("#[repr(C, align(4))]"));
    assert!(generated.code.contains("#[repr(C, align(8))]"));
    assert!(generated.code.contains("pub maybe_field: ReadSchemaPath<"));
    assert!(generated.code.contains("pub writable: SchemaPath<"));
}

#[test]
fn dirty_mask_covers_exactly_sixty_four_fields() {
    let fields = (0..65)
        .map(|index| format!("    field_{index}: Int\n"))
        .collect::<Vec<_>>();
    let source = format!(
        "@fret(1)\nstruct Fits {{\n{}}}\nstruct Overflows {{\n{}}}\nextern readonly fits: Fits\nextern readonly overflows: Overflows\n",
        fields[..64].concat(),
        fields.concat(),
    );
    let generated = generate(&parse_blueprint(&source).unwrap(), &Options::default()).unwrap();
    assert!(generated.code.contains("pub mod fits {"));
    assert!(
        generated
            .code
            .contains("pub const ALL_DIRTY: u64 = 18446744073709551615;")
    );
    assert!(generated.code.contains("*dirty |= 0x8000000000000000;"));
    assert!(!generated.code.contains("pub mod overflows {"));
    assert!(generated.code.contains("pub overflows: ReadSchemaPath<"));
}
