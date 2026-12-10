use std::{
    ffi::OsStr,
    fs,
    io::ErrorKind,
    mem::{align_of, offset_of, size_of},
    path::Path,
    process::{Command, Output},
};

use fret_bindgen::{Generated, Options, TargetLanguage, generate};
use fret_data::parse_blueprint;

include!("../fixtures/push_constants.rs");

const TELEMETRY: &str = r#"@fret(1)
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

#[test]
fn generated_block_has_natural_offsets_and_an_independent_dirty_mask() {
    let generated = generate(&parse_blueprint(TELEMETRY).unwrap(), &Options::default()).unwrap();
    let fixture = include_str!("../fixtures/push_constants.rs")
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
    let mut dirty = 0;
    block.set_uv([0.25, 0.75], &mut dirty);
    block.set_rotation([0.0, 0.0, 0.0, 1.0], &mut dirty);
    block.set_armed(true, &mut dirty);
    assert_eq!(dirty, (1 << 2) | (1 << 7) | (1 << 8));
    assert_eq!(block.get_uv(), [0.25, 0.75]);
    assert_eq!(block.get_rotation(), [0.0, 0.0, 0.0, 1.0]);
    assert!(block.get_armed());
    assert!(!block.get_active());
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

    for target in [
        TargetLanguage::C99,
        TargetLanguage::Cpp20,
        TargetLanguage::CSharp,
    ] {
        let options = Options {
            target,
            ..Options::default()
        };
        let generated = generate(&parse_blueprint(&source).unwrap(), &options).unwrap();
        assert!(generated.code.contains("FretOverflows"));
        assert!(generated.code.contains("field_field_64"));
    }
}

fn telemetry(target: TargetLanguage) -> Generated {
    let options = Options {
        target,
        ..Options::default()
    };
    generate(&parse_blueprint(TELEMETRY).unwrap(), &options).unwrap()
}

fn available(command: &OsStr) -> Option<Output> {
    let result = Command::new(command).arg("--version").output();
    match result {
        Ok(output) => Some(successful(output)),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            eprintln!("skipped native layout execution: {command:?} is unavailable");
            None
        }
        Err(error) => panic!("could not start {command:?}: {error}"),
    }
}

fn successful(output: Output) -> Output {
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    output
}

const OFFSETS: &[(&str, usize)] = &[
    ("ready", offset_of!(Block, ready)),
    ("counter", offset_of!(Block, counter)),
    ("uv", offset_of!(Block, uv)),
    ("position", offset_of!(Block, position)),
    ("active", offset_of!(Block, active)),
    ("tint", offset_of!(Block, tint)),
    ("weight", offset_of!(Block, weight)),
    ("rotation", offset_of!(Block, rotation)),
    ("armed", offset_of!(Block, armed)),
];

#[test]
fn c99_and_cpp20_headers_match_rust_offsets_and_alignment() {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    for (target, compiler, standard, file, initializer) in [
        (TargetLanguage::C99, "clang", "-std=c99", "layout.c", "{0}"),
        (
            TargetLanguage::Cpp20,
            "clang++",
            "-std=c++20",
            "layout.cpp",
            "{}",
        ),
    ] {
        let generated = telemetry(target);
        assert_eq!(
            generated.manifest.schema_hash,
            telemetry(TargetLanguage::Rust).manifest.schema_hash
        );
        assert!(generated.code.contains("field_position[3]"));
        assert!(generated.code.contains("field_rotation[4]"));
        if available(OsStr::new(compiler)).is_none() {
            continue;
        }
        let layout = OFFSETS
            .iter()
            .map(|(field, offset)| {
                format!("    if (offsetof(FretHudSample, field_{field}) != {offset}) return 1;\n")
            })
            .collect::<String>();
        let size = size_of::<Block>();
        let align = align_of::<Block>();
        let program = format!(
            r#"#include "pod.h"
#include "pod.h"

struct Container {{ char lead; FretHudSample value; }};

int main(void) {{
    FretHudSample block = {initializer};
    if (sizeof(FretHudSample) != {size}) return 1;
    if (offsetof(struct Container, value) != {align}) return 1;
{layout}    block.field_counter = UINT64_MAX;
    block.field_position[2] = 3.0f;
    if (block.field_counter != UINT64_MAX || block.field_position[2] != 3.0f) return 1;
    return 0;
}}
"#
        );
        fs::write(dir.path().join("pod.h"), generated.code).unwrap();
        fs::write(dir.path().join(file), program).unwrap();
        let mut command = Command::new(compiler);
        command.current_dir(dir.path()).args([
            standard,
            "-Wall",
            "-Wextra",
            "-Werror",
            "-pedantic-errors",
        ]);
        if cfg!(windows) && target == TargetLanguage::Cpp20 {
            // GitHub's windows-latest image pairs Clang 20 with MSVC 14.52+ STL headers,
            // which emit STL1000 unless this documented MSVC STL opt-in macro is defined.
            command.arg("-D_ALLOW_COMPILER_AND_STL_VERSION_MISMATCH");
        }
        successful(command.args([file, "-o", "layout.exe"]).output().unwrap());
        successful(
            Command::new(dir.path().join("layout.exe"))
                .output()
                .unwrap(),
        );
    }
}

#[test]
fn csharp_schema_matches_rust_field_offsets_and_byte_widths() {
    let generated = telemetry(TargetLanguage::CSharp);
    assert_eq!(
        generated.manifest.schema_hash,
        telemetry(TargetLanguage::Rust).manifest.schema_hash
    );
    assert!(
        generated
            .code
            .contains("[StructLayout(LayoutKind.Explicit, Size = 112)]")
    );
    assert!(
        generated
            .code
            .contains("[FieldOffset(32)] public Vec3 field_position;")
    );
    let Some(sdk) = available(OsStr::new("dotnet")) else {
        return;
    };
    let version = String::from_utf8(sdk.stdout).unwrap();
    let major = version
        .split('.')
        .next()
        .unwrap()
        .trim()
        .parse::<u32>()
        .unwrap();
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    fs::write(dir.path().join("Pod.cs"), generated.code).unwrap();
    fs::write(dir.path().join("Layout.csproj"), format!(
        "<Project Sdk=\"Microsoft.NET.Sdk\"><PropertyGroup><OutputType>Exe</OutputType><TargetFramework>net{major}.0</TargetFramework><NuGetAudit>false</NuGetAudit></PropertyGroup></Project>"
    )).unwrap();
    fs::write(
        dir.path().join("NuGet.Config"),
        "<configuration><packageSources><clear /></packageSources></configuration>",
    )
    .unwrap();
    let layout = OFFSETS.iter().map(|(field, offset)| {
        format!("if (Marshal.OffsetOf<FretHudSample>(nameof(FretHudSample.field_{field})).ToInt32() != {offset}) return 1;\n")
    }).collect::<String>();
    let size = size_of::<Block>();
    let align = align_of::<Block>();
    let hash = generated.manifest.schema_hash;
    let counter_offset = offset_of!(Block, counter);
    let z_offset = offset_of!(Block, position) + 2 * size_of::<f32>();
    fs::write(
        dir.path().join("Program.cs"),
        format!(
            r#"using System;
using System.Runtime.InteropServices;

if (FretBindingSchema.Hash != {hash}UL || Marshal.SizeOf<FretHudSample>() != {size}) return 1;
if (FretHudSample.AbiAlignment != {align}) return 1;
{layout}
var blocks = new FretHudSample[2];
blocks[1].field_counter = ulong.MaxValue;
blocks[1].field_position.Z = 3;
var bytes = MemoryMarshal.AsBytes(blocks.AsSpan());
if (bytes.Length != 2 * {size}) return 1;
if (MemoryMarshal.Read<ulong>(bytes.Slice({size} + {counter_offset})) != ulong.MaxValue) return 1;
if (MemoryMarshal.Read<float>(bytes.Slice({size} + {z_offset})) != 3) return 1;
return 0;
"#
        ),
    )
    .unwrap();
    run_dotnet(dir.path());
}

fn run_dotnet(directory: &Path) {
    successful(
        Command::new("dotnet")
            .current_dir(directory)
            .env("DOTNET_CLI_HOME", directory)
            .env("DOTNET_CLI_TELEMETRY_OPTOUT", "1")
            .env("DOTNET_NOLOGO", "1")
            .env("DOTNET_GENERATE_ASPNET_CERTIFICATE", "false")
            .args([
                "run",
                "--configuration",
                "Release",
                "--project",
                "Layout.csproj",
            ])
            .output()
            .unwrap(),
    );
}
