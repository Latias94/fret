mod support;

use fret_compiler::{
    CompileOutput, DOMAIN_PKGID, MemoryPackageFs, WorkspaceManifest, blake3_64, blake3_128,
    blake3_128_domain,
};
use fret_loader::{
    ACTION_FLAG_HAS_SECRET_FIELD, BundleRole, DagOwnerKind, EntryPortKind, FIRST_NOMINAL_TYPE_ID,
    FMT_PRECISION_FLAG, FRETPAK_ENTRY_LEN, FRETPAK_HEADER_LEN, LoadError, MountProfile,
    NULLABLE_TYPE_BIT, NominalTypeHeader, NominalTypeKind, OP_BRANCH_FALSE, OP_BUILD_GRADIENT,
    OP_BUILD_RICH_TEXT, OP_CONST_COLOR, OP_CONST_SCALAR, OP_CONSTRUCT_SIZE, OP_EQ_NE_CMP,
    OP_FIELD_OR_TUPLE_GET, OP_FORMAT, OP_IS_VARIANT, OP_LIST_LEN, OP_LOAD_I18N, OP_LOAD_TOKEN,
    OP_MAKE_COMPOSITE, OP_PHI_MERGE, OP_PURE_ARITH, OP_PURE_CLAMP, OP_PURE_COLOR_OP, OP_RICH_SPAN,
    OP_VARIANT_PAYLOAD_GET, OP_WRAP_SECRET, SafeBytes, SectionKind, StaticAdmissionSummary,
    TAINT_CONTAINS_SECRET, TAINT_OUTER_SECRET, TAINT_PUBLIC, TY_ANGLE_ID, TY_BOOL_ID, TY_COLOR_ID,
    TY_DURATION_ID, TY_GRADIENT_ID, TY_INT_ID, TY_LENGTH_ID, TY_NUMBER_ID, TY_RATIO_ID,
    TY_RICH_SPAN_ID, TY_RICH_TEXT_ID, TY_SIZE_SPEC_ID, TY_STRING_ID, TY_U64_ID, builtin_coarse_ty,
    check_mod_admission_and_semver, taint_of_type_id, verify_flat_expr_dag_directory,
    verify_fretpak_envelope, verify_single_flat_expr_dag, verify_static_rgba_slot,
    verify_type_table,
};
use fret_syntax::ast::{AstNode, Module};
use support::{Bundle, compile};

const SPEC: &str = include_str!("../../../docs/fret-language-spec.md");
const PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0x3f, 0x5f, 0xe6,
    0x3f, 0x00, 0x07, 0x15, 0x02, 0xba, 0x77, 0x12, 0xbb, 0xd4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45,
    0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];
const CUE: &[u8] = b"RIFF\x26\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0data\x02\0\0\0\0\0";

const STUDIO_MANIFEST: &str = r#"
[package]
name = "studio_workbench"
version = "1.0.0"
role = "app"
entry = "src/workbench.fret"

[exports]
"." = "src/workbench.fret"
"./types" = "src/studio_types.fret"

[fonts.families]
"Inter" = { files = ["assets/studio-sans.ttf"] }
"JetBrains Mono" = { files = ["assets/studio-mono.ttf"], fallback = ["Inter"] }
"#;

const STUDIO_TYPES: &str = r#"@fret(1)
export type RowKey = u64
export type OutlinerAdapter<T> = VirtualAdapter<T>

struct Material {
    name: String
}

export struct SceneNode {
    id: RowKey
    name: String
    depth: Int
    has_error: Bool
    material: Material
    children: List<SceneNode>
}

export struct InspectorModel {
    material_name: String
    roughness: Number
    coat_weight: Number
}
"#;

const STUDIO_CONTROLS: &str = r#"@fret(1)
export component Accordion(title: String, open: Bool) {
    col {
        text(title)
        if open {
            slot
        }
    }
}

export component ScrubNumber(inout! value: Number, ...root: Props<Layout>) {
    frame(...root) {
        text(f"{value}")
    }
}

export component SplitPanel(inout! ratio: Ratio, ...root: Props<Layout>) {
    row(...root) {
        col(w: fr(ratio)) {
            slot first
        }
        col(w: 1fr) {
            slot second
        }
    }
}

export component TextInput(inout! value: String, ...root: Props<Layout>) {
    text(value, ...root)
}
"#;

const GAME_MANIFEST: &str = r#"
[package]
name = "@fret_ui/game"
version = "1.0.0"
role = "library"

[exports]
"./tokens.fret" = "src/tokens.fret"
"./types.fret" = "src/types.fret"
"./controls.fret" = "src/controls.fret"

[fonts.families]
"HUD Sans" = { files = ["assets/hud-sans.ttf"] }

[assets]
include = ["assets/threat_arc.png"]
"#;

const GAME_TOKENS: &str = r##"@fret(1)
export tokens GameTokens {
    panel: Color = #141922
    panel_hover: Color = #29313c
    radius: Length = 6dp
    outline: Color = #384456
    ink: Color = #e8edf4
    ink_muted: Color = #9caac1
    font: String = "HUD Sans"
    focus_ring: Color = #41b6ef
    rarity {
        epic: Color = #aa75e6
        legendary: Color = #ffd166
    }
    type {
        compass: TextStyle = { font_family: "HUD Sans", font_size: 0.85rem, line_height: 1.2x }
    }
    icons {
        threat_arc: AssetRef<Icon> = "assets/threat_arc.png"
    }
}
"##;

const GAME_TYPES: &str = r#"@fret(1)
export enum Rarity { Common, Rare, Epic, Legendary }
export enum SlotState { Ready, Cooldown, Oom, Locked }

export struct TransferSlotItem {
    id: RowKey
    rarity: Rarity
    state: SlotState
    icon: AssetRef<Icon>
    stacks: Int
    hotkey: String
    reservation_code: Secret<String>
}
"#;

const GAME_CONTROLS: &str = r#"@fret(1)
export component ProgressBar(value: Ratio, ...root: Props<Layout>) {
    row(...root) {
        frame(w: fr(value), h: 1fr)
    }
}
"#;

const INVENTORY_MANIFEST: &str = r#"
[package]
name = "@phantom_rpg/hud"
version = "1.4.2"
role = "app"
entry = "src/inventory.fret"

[dependencies]
"@fret_ui/game" = { path = "../game" }

[exports]
"." = "src/inventory.fret"

[fonts.families]
"HUD Sans" = { files = ["assets/hud-sans.ttf"] }
"#;
const INVENTORY_VERSION: [u16; 3] = [1, 4, 2];

const MOD_MANIFEST: &str = r#"
[package]
name = "obsidian_gold_inventory_mod"
version = "1.2.0"
role = "mod"
entry = "src/override.fret"

[mod]
target = "@phantom_rpg/hud"
target_version = ">=1.0, <2.0"

[assets]
include = ["assets/frames/*.png"]
"#;

const HUD_MANIFEST: &str = r#"
[package]
name = "phantom_hud"
version = "1.0.0"
role = "app"
entry = "src/hud.fret"

[dependencies]
"@fret_ui/game" = { path = "../game" }

[exports]
"." = "src/hud.fret"

[fonts.families]
"HUD Sans" = { files = ["assets/hud-sans.ttf"] }

[assets]
include = ["assets/phantom/cutin.wav"]

[i18n]
canonical = "locales/en-US.ftl"
"#;

const HUD_READOUT_MANIFEST: &str = r#"
[package]
name = "phantom_hud_readout"
version = "1.0.0"
role = "app"
entry = "src/readout.fret"

[exports]
"." = "src/readout.fret"
"#;

const HUD_READOUT: &str = r#"@fret(1)
struct Callsign {
    label: String
}

action relay(value: Secret<String?>) = "hud.relay"

export component PhantomHudReadout(
    inout! charge: Number,
    hidden_charge: Secret<Number>,
    pilot: Secret<Callsign>,
    tracked: Secret<Callsign?>,
    guest: Secret<String>? = null,
) {
    event acknowledged()
    out energy: Number = charge

    col(w: 240dp, h: .fit) {
        on press => emit relay(value: tracked?.label)
        text(f"Shield {hidden_charge:.2}", w: 180dp, truncate: true)
        rich_text(rich([span("Pilot "), span(pilot.label), span(guest ?? "Unknown")]), w: 180dp, h: 28dp)
    }
}
"#;

fn exemplar(letter: char) -> &'static str {
    let section = SPEC
        .split_once("\n## 6. Three Complete")
        .expect("frozen exemplar section")
        .1
        .split_once("\n## 7.")
        .expect("end of frozen exemplar section")
        .0;
    let (_, heading) = section
        .split_once(&format!("\n### Exemplar {letter}: "))
        .unwrap_or_else(|| panic!("frozen exemplar {letter}"));
    let (_, source) = heading
        .split_once("\n```fret\n")
        .expect("opening Fret fence");
    let end = source.find("\n```").expect("closing Fret fence");
    &source[..=end]
}

fn split_inventory(source: &str) -> (String, String) {
    let parsed = fret_syntax::parse(source);
    assert!(parsed.is_ok(), "{:#?}", parsed.diagnostics());
    let module = Module::cast(parsed.root()).expect("inventory module");
    let mut overrides = module.mod_overrides();
    let override_decl = overrides.next().expect("inventory Mod override");
    assert!(overrides.next().is_none());
    let span = override_decl.syntax().range();
    let range = span.start as usize..span.end as usize;
    let original_override = &source[range.clone()];
    assert_eq!(original_override, override_decl.syntax().text());

    let app = [&source[..range.start], &source[range.end..]].concat();
    let header = module.header().expect("inventory revision header");
    let mod_source = format!("{}\n{original_override}\n", header.syntax().text());
    (app, mod_source)
}

fn metrics_font() -> Vec<u8> {
    // Metrics-only TrueType SFNT, with a padded 54-byte `head` and a 36-byte `hhea`.
    let mut bytes = vec![0; 136];
    bytes[..12].copy_from_slice(b"\0\x01\0\0\0\x02\0\x20\0\x01\0\0");
    bytes[12..16].copy_from_slice(b"head");
    bytes[20..24].copy_from_slice(&44u32.to_be_bytes());
    bytes[24..28].copy_from_slice(&54u32.to_be_bytes());
    bytes[28..32].copy_from_slice(b"hhea");
    bytes[36..40].copy_from_slice(&100u32.to_be_bytes());
    bytes[40..44].copy_from_slice(&36u32.to_be_bytes());
    bytes[44..52].copy_from_slice(b"\0\x01\0\0\0\x01\0\0");
    bytes[56..60].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes());
    bytes[62..64].copy_from_slice(&1_000u16.to_be_bytes());
    bytes[100..104].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    bytes[104..106].copy_from_slice(&800i16.to_be_bytes());
    bytes[106..108].copy_from_slice(&(-200i16).to_be_bytes());
    bytes[108..110].copy_from_slice(&100i16.to_be_bytes());
    bytes[134..136].copy_from_slice(&1u16.to_be_bytes());

    let checksum = |data: &[u8]| {
        let (words, tail) = data.as_chunks::<4>();
        assert!(tail.is_empty());
        words.iter().fold(0u32, |sum, &word| {
            sum.wrapping_add(u32::from_be_bytes(word))
        })
    };
    let head_checksum = checksum(&bytes[44..100]);
    let hhea_checksum = checksum(&bytes[100..136]);
    bytes[16..20].copy_from_slice(&head_checksum.to_be_bytes());
    bytes[32..36].copy_from_slice(&hhea_checksum.to_be_bytes());
    let adjustment = 0xB1B0_AFBAu32.wrapping_sub(checksum(&bytes));
    bytes[52..56].copy_from_slice(&adjustment.to_be_bytes());
    bytes
}

fn game_fs() -> MemoryPackageFs {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text("workshop/game/fret.toml", GAME_MANIFEST);
    fs.insert_text("workshop/game/src/tokens.fret", GAME_TOKENS);
    fs.insert_text("workshop/game/src/types.fret", GAME_TYPES);
    fs.insert_text("workshop/game/src/controls.fret", GAME_CONTROLS);
    fs.insert_bytes("workshop/game/assets/hud-sans.ttf", metrics_font());
    fs.insert_bytes("workshop/game/assets/threat_arc.png", PNG.to_vec());
    fs
}

fn inventory_workspace() -> (MemoryPackageFs, WorkspaceManifest) {
    let (app_source, mod_source) = split_inventory(exemplar('B'));
    let mut fs = game_fs();
    fs.insert_text(
        "workshop/fret.toml",
        "[workspace]\nmembers = [\"inventory\", \"obsidian\", \"game\"]\n",
    );
    fs.insert_text("workshop/inventory/fret.toml", INVENTORY_MANIFEST);
    fs.insert_text("workshop/inventory/src/inventory.fret", app_source);
    fs.insert_bytes("workshop/inventory/assets/hud-sans.ttf", metrics_font());
    fs.insert_text("workshop/obsidian/fret.toml", MOD_MANIFEST);
    fs.insert_text("workshop/obsidian/src/override.fret", mod_source);
    fs.insert_bytes("workshop/obsidian/assets/frames/obsidian.png", PNG.to_vec());
    let workspace = WorkspaceManifest {
        members: ["inventory", "obsidian", "game"].map(str::to_owned).into(),
        ..WorkspaceManifest::default()
    };
    (fs, workspace)
}

fn verify_app(output: &CompileOutput, version: [u16; 3]) -> Bundle<'_> {
    let snapshot = output.abi_snapshot.as_ref().expect("App ABI snapshot");
    let bundle = Bundle::verify(
        output.fretb.as_deref().expect("App .fretb"),
        BundleRole::App,
        Some(snapshot.host_schema_hash),
    );
    assert_eq!(bundle.header.presentation_hash, snapshot.presentation_hash);
    let admission = decode_admission(&bundle);
    assert_eq!(admission.pkg_semver, version);
    assert!(!admission.has_target_range);
    assert_eq!(admission.target_min_semver, [0; 3]);
    assert_eq!(admission.target_max_excl_semver, [0; 3]);
    assert!(output.fretpak.is_none());
    bundle
}

fn decode_admission(bundle: &Bundle<'_>) -> StaticAdmissionSummary {
    StaticAdmissionSummary::decode_48b(
        bundle.require_section(SectionKind::StaticAdmission),
        bundle.header.role,
    )
    .expect("valid StaticAdmission section")
}

#[derive(Debug, Default)]
struct TypeTable<'a> {
    headers: Vec<NominalTypeHeader>,
    children: Vec<u16>,
    unit_variants: &'a [u8],
}

impl<'a> TypeTable<'a> {
    fn verify(bundle: &Bundle<'a>) -> Self {
        let Some(section) = bundle.section(SectionKind::TypeAndSchemaTable) else {
            verify_type_table(&[], &[], bundle.header.role).unwrap();
            return Self::default();
        };
        let bytes = SafeBytes(section);
        let count = bytes.u32_le(0).expect("nominal count") as usize;
        let child_count = bytes.u32_le(4).expect("child TypeId count") as usize;
        assert!(count <= usize::from(NULLABLE_TYPE_BIT - FIRST_NOMINAL_TYPE_ID));

        let headers = bytes
            .slice(16, count * 12)
            .expect("nominal headers")
            .as_chunks::<12>()
            .0
            .iter()
            .map(|record| {
                let record = SafeBytes(record);
                if bundle.header.role == BundleRole::App
                    || record.u8_at(0) != Some(NominalTypeKind::Enum as u8)
                {
                    assert_eq!(record.u16_le(2), Some(0));
                    assert_eq!(record.u16_le(10), Some(0));
                }
                NominalTypeHeader {
                    kind: NominalTypeKind::from_u8(record.u8_at(0).unwrap()).expect("type kind"),
                    declared_taint: record.u8_at(1).unwrap(),
                    child_offset: record.u32_le(4).unwrap(),
                    child_count: record.u16_le(8).unwrap(),
                }
            })
            .collect::<Vec<_>>();
        let children_off = 16 + count * 12;
        let children = bytes
            .slice(children_off, child_count * 2)
            .expect("nominal child TypeIds")
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_le_bytes)
            .collect::<Vec<_>>();
        let unit_variants = bytes
            .slice(children_off + child_count * 2, child_count.div_ceil(8))
            .expect("enum unit-variant bitmap");
        let used_tail_bits = child_count % 8;
        if used_tail_bits != 0 {
            assert_eq!(unit_variants.last().unwrap() >> used_tail_bits, 0);
        }
        verify_type_table(&headers, &children, bundle.header.role).expect("valid nominal types");
        let table = Self {
            headers,
            children,
            unit_variants,
        };
        for header in &table.headers {
            for (index, &child) in table.children_of(header).iter().enumerate() {
                if table.is_unit_variant(header, index) {
                    assert_eq!(header.kind, NominalTypeKind::Enum);
                    assert_eq!(child, TY_BOOL_ID);
                }
            }
        }
        table
    }

    fn header(&self, type_id: u16) -> Option<&NominalTypeHeader> {
        let index = (type_id & !NULLABLE_TYPE_BIT).checked_sub(FIRST_NOMINAL_TYPE_ID)?;
        self.headers.get(usize::from(index))
    }

    fn children_of(&self, header: &NominalTypeHeader) -> &[u16] {
        let start = header.child_offset as usize;
        &self.children[start..start + usize::from(header.child_count)]
    }

    fn is_unit_variant(&self, header: &NominalTypeHeader, index: usize) -> bool {
        let bit = header.child_offset as usize + index;
        self.unit_variants[bit / 8] & (1 << (bit % 8)) != 0
    }

    fn unwrap_secret(&self, ty: u16) -> Option<u16> {
        let header = self.header(ty)?;
        (header.kind == NominalTypeKind::SecretWrap).then(|| self.children_of(header)[0])
    }

    fn secret_of(&self, inner: u16) -> Option<u16> {
        let index = self.headers.iter().position(|header| {
            header.kind == NominalTypeKind::SecretWrap && self.children_of(header) == [inner]
        })?;
        Some(FIRST_NOMINAL_TYPE_ID + u16::try_from(index).ok()?)
    }

    fn coarse(&self, ty: u16) -> Option<u8> {
        let inner = self.unwrap_secret(ty).unwrap_or(ty) & !NULLABLE_TYPE_BIT;
        builtin_coarse_ty(inner).or_else(|| {
            let nominal = self.header(inner)?;
            Some(if nominal.kind == NominalTypeKind::Enum {
                11
            } else {
                14
            })
        })
    }

    fn taint(&self, ty: u16) -> Option<u8> {
        taint_of_type_id(ty, &|id| {
            self.header(id).map(|nominal| nominal.declared_taint)
        })
    }

    fn child(&self, opcode: u8, ty: u16, index: u16, field: u16) -> Option<u16> {
        if opcode == OP_LIST_LEN {
            return if self.unwrap_secret(ty).is_some() {
                self.secret_of(TY_INT_ID)
            } else {
                Some(TY_INT_ID)
            };
        }
        let nominal = self.header(ty)?;
        let index = if nominal.kind == NominalTypeKind::List {
            0
        } else {
            usize::from(index)
        };
        let child = *self.children_of(nominal).get(index)?;
        match opcode {
            OP_IS_VARIANT if nominal.kind == NominalTypeKind::Enum => Some(child),
            OP_VARIANT_PAYLOAD_GET if self.is_unit_variant(nominal, index) => None,
            OP_VARIANT_PAYLOAD_GET if field != 0 => self
                .children_of(self.header(child)?)
                .get(usize::from(field - 1))
                .copied(),
            _ => Some(child),
        }
    }

    fn empty_composite(&self, ty: u16, variant: u16) -> Option<u16> {
        let nominal = self.header(ty)?;
        match nominal.kind {
            NominalTypeKind::Enum => (variant < nominal.child_count
                && self.is_unit_variant(nominal, usize::from(variant)))
            .then_some(ty),
            NominalTypeKind::Struct | NominalTypeKind::Tuple | NominalTypeKind::List => {
                (variant == 0).then_some(ty)
            }
            NominalTypeKind::SecretWrap => None,
        }
    }
}

#[derive(Debug)]
struct Dag<'a> {
    result_taint: u8,
    raw_ops: &'a [u8],
}

impl Dag<'_> {
    fn ops(&self) -> impl Iterator<Item = [u8; 8]> + '_ {
        self.raw_ops.as_chunks::<8>().0.iter().copied()
    }
}

#[derive(Debug)]
struct DagPools<'a> {
    constants: &'a [u8],
    sources: Vec<&'a [u8]>,
}

impl<'a> DagPools<'a> {
    fn decode(bundle: &Bundle<'a>, types: &TypeTable<'_>, expected_dag_count: usize) -> Self {
        let raw = bundle.require_section(SectionKind::StringAndSymPool);
        let bytes = SafeBytes(raw);
        let string_count = bytes.u32_le(0).expect("string count") as usize;
        let string_bytes = bytes.u32_le(4).expect("UTF-8 pool length") as usize;
        let locale_count = bytes.u32_le(8).expect("locale count") as usize;
        let constant_count = bytes.u32_le(12).expect("constant count") as usize;
        let dag_count = bytes.u32_le(16).expect("DAG source directory count") as usize;
        let source_count = bytes.u32_le(20).expect("source count") as usize;
        assert!(bytes.is_all_zero(24, 32));
        assert_eq!(dag_count, expected_dag_count);

        let strings_off = 32 + string_count * 8;
        let locales_off = strings_off + string_bytes;
        let constants_off = locales_off + locale_count * 4;
        let sources_dir_off = constants_off + constant_count * 24;
        let sources_off = sources_dir_off + dag_count * 8;
        assert_eq!(raw.len(), sources_off + source_count * 8);
        let strings = SafeBytes(&raw[strings_off..locales_off]);
        for record in raw[32..strings_off].as_chunks::<8>().0 {
            let record = SafeBytes(record);
            let text = strings
                .slice(
                    record.u32_le(0).unwrap() as usize,
                    record.u32_le(4).unwrap() as usize,
                )
                .expect("string bytes in pool");
            assert!(std::str::from_utf8(text).is_ok());
        }
        for locale in raw[locales_off..constants_off].as_chunks::<4>().0 {
            assert!((SafeBytes(locale).u32_le(0).unwrap() as usize) < string_count);
        }

        let constants = &raw[constants_off..sources_dir_off];
        for record in constants.as_chunks::<24>().0 {
            let record = SafeBytes(record);
            assert!(record.is_all_zero(3, 8));
            let ty = record.u16_le(0).unwrap();
            assert_eq!(types.taint(ty), Some(TAINT_PUBLIC));
            match record.u8_at(2).unwrap() {
                0 => assert!(record.is_all_zero(16, 24)),
                1 => {
                    assert_eq!(ty & !NULLABLE_TYPE_BIT, TY_STRING_ID);
                    assert!((record.u32_le(8).unwrap() as usize) < string_count);
                    assert!(record.is_all_zero(12, 24));
                }
                2 => {
                    assert_eq!(ty, TY_COLOR_ID);
                    let rgba =
                        [8, 12, 16, 20].map(|off| f32::from_bits(record.u32_le(off).unwrap()));
                    verify_static_rgba_slot(
                        rgba,
                        bundle.header.role,
                        MountProfile::default().allow_mod_hdr_headroom,
                    )
                    .expect("valid color constant");
                }
                kind => panic!("unknown DAG constant kind {kind}"),
            }
        }

        let mut first = 0;
        let sources = raw[sources_dir_off..sources_off]
            .as_chunks::<8>()
            .0
            .iter()
            .map(|record| {
                let record = SafeBytes(record);
                assert_eq!(record.u32_le(0).unwrap() as usize, first);
                let count = record.u32_le(4).unwrap() as usize;
                let records = bytes
                    .slice(sources_off + first * 8, count * 8)
                    .expect("DAG source records");
                first += count;
                let mut previous = None;
                for source in records.as_chunks::<8>().0 {
                    let source = SafeBytes(source);
                    let key = source_key(source);
                    assert!(previous.is_none_or(|previous| previous < key));
                    assert_eq!(source.u8_at(1), Some(0));
                    assert!(types.taint(source.u16_le(6).unwrap()).is_some());
                    previous = Some(key);
                }
                records
            })
            .collect();
        assert_eq!(first, source_count);
        Self { constants, sources }
    }

    fn constant_count(&self) -> usize {
        self.constants.len() / 24
    }

    fn const_ty(&self, slot: usize, color: bool) -> Option<u16> {
        let bytes = SafeBytes(self.constants);
        let off = slot * 24;
        let kind = bytes.u8_at(off + 2)?;
        if color == (kind == 2) {
            bytes.u16_le(off)
        } else {
            None
        }
    }

    fn source_ty(&self, index: usize, opcode: u8, a: u16, b: u16) -> Option<u16> {
        self.sources[index]
            .as_chunks::<8>()
            .0
            .iter()
            .map(|record| SafeBytes(record))
            .find(|&record| source_key(record) == (opcode, a, b))?
            .u16_le(6)
    }
}

fn source_key(record: SafeBytes<'_>) -> (u8, u16, u16) {
    (
        record.u8_at(0).unwrap(),
        record.u16_le(2).unwrap(),
        record.u16_le(4).unwrap(),
    )
}

fn verify_dags<'a>(bundle: &Bundle<'a>, types: &TypeTable<'_>) -> Vec<Dag<'a>> {
    let Some(raw) = bundle.section(SectionKind::FlatExprDag) else {
        let pools = DagPools::decode(bundle, types, 0);
        assert_eq!(pools.constant_count(), 0);
        return Vec::new();
    };
    let role = bundle.header.role;
    let (count, ops_start) =
        verify_flat_expr_dag_directory(raw, role).expect("valid DAG directory");
    let pools = DagPools::decode(bundle, types, count);
    let bytes = SafeBytes(raw);
    (0..count)
        .map(|index| {
            let desc = SafeBytes(bytes.slice(16 + index * 16, 16).unwrap());
            let ops_off = desc.u32_le(0).unwrap() as usize;
            let ops_len = usize::from(desc.u16_le(4).unwrap());
            let result = desc.u16_le(6).unwrap();
            let result_taint = desc.u8_at(8).unwrap();
            let owner = DagOwnerKind::from_u8(desc.u8_at(9).unwrap()).unwrap();
            let const_base = desc.u32_le(12).unwrap() as usize;
            let const_end = if index + 1 < count {
                bytes.u32_le(16 + (index + 1) * 16 + 12).unwrap() as usize
            } else {
                pools.constant_count()
            };
            if index == 0 {
                assert_eq!(const_base, 0);
            }
            assert!(const_base <= const_end && const_end <= pools.constant_count());
            let raw_ops = bytes.slice(ops_start + ops_off * 8, ops_len * 8).unwrap();
            let const_ty = |id, color| {
                let slot = const_base + usize::from(id);
                (slot < const_end)
                    .then(|| pools.const_ty(slot, color))
                    .flatten()
            };
            verify_single_flat_expr_dag(
                raw_ops,
                role,
                owner,
                MountProfile::default().allow_mod_hdr_headroom,
                result,
                result_taint,
                |ty| types.coarse(ty),
                |ty| types.header(ty).map(|header| header.kind),
                |ty| types.header(ty).map(|header| header.declared_taint),
                |ty| types.unwrap_secret(ty),
                |opcode, a, b| match opcode {
                    OP_CONST_COLOR => const_ty(a, true),
                    OP_MAKE_COMPOSITE => types.empty_composite(a, b),
                    _ => pools.source_ty(index, opcode, a, b),
                },
                |opcode, ty, a, b| types.child(opcode, ty, a, b),
                |opcode, _, _, a, b, c, arg_a, _, arg_c| match opcode {
                    OP_CONST_SCALAR => const_ty(arg_a, false),
                    OP_LOAD_I18N => pools.source_ty(index, opcode, arg_a, 0),
                    _ => infer_fixture_opcode(types, opcode, [a, b, c], arg_c),
                },
            )
            .unwrap_or_else(|error| {
                panic!("{role:?} {owner:?} DAG {index} (TypeId {result}): {error}\n{raw_ops:02x?}")
            });
            Dag {
                result_taint,
                raw_ops,
            }
        })
        .collect()
}

fn infer_fixture_opcode(
    types: &TypeTable<'_>,
    opcode: u8,
    operands: [Option<u16>; 3],
    mode: u16,
) -> Option<u16> {
    let public_types = operands.map(|ty| ty.map(|ty| types.unwrap_secret(ty).unwrap_or(ty)));
    let result = match opcode {
        OP_EQ_NE_CMP => TY_BOOL_ID,
        OP_FORMAT => TY_STRING_ID,
        OP_RICH_SPAN => TY_RICH_SPAN_ID,
        OP_BUILD_RICH_TEXT => TY_RICH_TEXT_ID,
        OP_BUILD_GRADIENT => TY_GRADIENT_ID,
        OP_PURE_COLOR_OP => TY_COLOR_ID,
        OP_PURE_CLAMP => public_types[0]?,
        // The fixtures use axis sizing via `fr` and `clamp`, with no grid track expressions.
        OP_CONSTRUCT_SIZE => TY_SIZE_SPEC_ID,
        OP_PURE_ARITH => infer_fixture_arithmetic(public_types, mode)?,
        _ => return None,
    };
    let secret = operands
        .into_iter()
        .flatten()
        .any(|ty| types.taint(ty).is_some_and(|taint| taint != TAINT_PUBLIC));
    if secret {
        types.secret_of(result)
    } else {
        Some(result)
    }
}

fn infer_fixture_arithmetic(operands: [Option<u16>; 3], mode: u16) -> Option<u16> {
    let numeric = |ty| matches!(ty, TY_INT_ID | TY_NUMBER_ID | TY_RATIO_ID);
    let dimension = |ty| matches!(ty, TY_LENGTH_ID | TY_ANGLE_ID | TY_DURATION_ID);
    match (operands, mode) {
        ([Some(TY_BOOL_ID), None, None], 6) => Some(TY_BOOL_ID), // logical not
        ([Some(ty), None, None], 5) if numeric(ty) || dimension(ty) => {
            Some(if ty == TY_RATIO_ID { TY_NUMBER_ID } else { ty })
        }
        ([Some(ty), None, None], 13) if numeric(ty) => Some(TY_RATIO_ID),
        ([Some(ty), None, None], 23) if numeric(ty) => Some(TY_NUMBER_ID),
        ([Some(TY_LENGTH_ID), None, None], 26) => Some(TY_SIZE_SPEC_ID),
        ([Some(a), Some(b), None], 7..=10) if (numeric(a) && numeric(b)) || a == b => {
            Some(TY_BOOL_ID)
        }
        ([Some(a), Some(b), None], 0..=4) if numeric(a) && numeric(b) => {
            Some(if a == TY_INT_ID && b == TY_INT_ID && mode != 3 {
                TY_INT_ID
            } else {
                TY_NUMBER_ID
            })
        }
        ([Some(a), Some(b), None], 0..=1) if a == b && dimension(a) => Some(a),
        ([Some(a), Some(b), None], 2..=3) if dimension(a) && numeric(b) => Some(a),
        ([Some(a), Some(b), None], 2) if numeric(a) && dimension(b) => Some(b),
        _ => None,
    }
}

#[test]
fn frozen_studio_workbench_links_recursive_scene_types() {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text("studio/fret.toml", STUDIO_MANIFEST);
    fs.insert_text("studio/src/workbench.fret", exemplar('A'));
    fs.insert_text("studio/src/studio_types.fret", STUDIO_TYPES);
    fs.insert_text("studio/src/controls/mod.fret", STUDIO_CONTROLS);
    fs.insert_bytes("studio/assets/studio-sans.ttf", metrics_font());
    fs.insert_bytes("studio/assets/studio-mono.ttf", metrics_font());

    let output = compile(&fs, "studio", None);
    let bundle = verify_app(&output, [1, 0, 0]);
    let bus = bundle.host_bus();
    assert_eq!(bus.header.extern_count, 3);
    for (index, key) in ["studio.active_node", "studio.inspector", "studio.outliner"]
        .into_iter()
        .enumerate()
    {
        assert_eq!(
            bus.extern_slot(index).unwrap().key_hash,
            blake3_64(key.as_bytes())
        );
    }
    assert_eq!(bus.header.action_count, 1);
    assert_eq!(bus.action(0).unwrap().key_hash, blake3_64(b"studio.select"));
    bundle.require_section(SectionKind::AssetAndFontTable);
    assert!(output.usage.used_font_families.contains("Inter"));
    assert!(output.usage.used_font_families.contains("JetBrains Mono"));

    let types = TypeTable::verify(&bundle);
    let (list, node) = types
        .headers
        .iter()
        .enumerate()
        .find_map(|(index, header)| {
            if header.kind != NominalTypeKind::List {
                return None;
            }
            let list_id = FIRST_NOMINAL_TYPE_ID + u16::try_from(index).unwrap();
            let &[element] = types.children_of(header) else {
                return None;
            };
            let node = types.header(element)?;
            (element > list_id
                && node.kind == NominalTypeKind::Struct
                && types.children_of(node).contains(&list_id))
            .then_some((header, node))
        })
        .expect("SceneNode must contain List<SceneNode> with a forward reference to SceneNode");
    assert_eq!(list.declared_taint, TAINT_PUBLIC);
    assert_eq!(
        &types.children_of(node)[..4],
        &[TY_U64_ID, TY_STRING_ID, TY_INT_ID, TY_BOOL_ID]
    );
    let dags = verify_dags(&bundle, &types);
    assert!(
        dags.iter().any(|dag| {
            dag.ops()
                .filter(|op| op[0] == OP_FIELD_OR_TUPLE_GET)
                .count()
                >= 2
                && dag.ops().any(|op| op[0] == OP_PHI_MERGE)
        }),
        "missing chained projection and fallback for active_node?.material.name"
    );

    let rebuilt = compile(&fs, "studio", None);
    assert!(
        output.fretb == rebuilt.fretb,
        "Studio .fretb must be deterministic"
    );
}

#[test]
fn frozen_inventory_app_links_parts_and_secret_types() {
    let (fs, workspace) = inventory_workspace();

    let app_output = compile(&fs, "workshop/inventory", Some(&workspace));
    let app = verify_app(&app_output, INVENTORY_VERSION);
    assert!(app_output.usage.used_dependencies.contains("@fret_ui/game"));
    let snapshot = app_output.abi_snapshot.as_ref().unwrap();
    for part in ["root", "slot", "badge", "hotkey"] {
        assert!(
            snapshot
                .export_parts
                .contains_key(&("InventoryTransfer".into(), part.into()))
        );
    }
    assert!(app.host_bus().header.control_wrap_count > 0);
    let app_types = TypeTable::verify(&app);
    assert!(app_types.headers.iter().any(|header| {
        header.kind == NominalTypeKind::SecretWrap
            && header.declared_taint == TAINT_OUTER_SECRET
            && app_types.children_of(header) == [TY_STRING_ID]
    }));
    assert!(app_types.headers.iter().any(|header| {
        header.kind == NominalTypeKind::Struct
            && header.declared_taint == TAINT_CONTAINS_SECRET
            && app_types
                .children_of(header)
                .iter()
                .any(|&field| app_types.unwrap_secret(field) == Some(TY_STRING_ID))
    }));
    assert!(app_types.headers.iter().any(|header| {
        header.kind == NominalTypeKind::Enum
            && header.child_count == 4
            && (0..4).all(|index| app_types.is_unit_variant(header, index))
    }));
    let app_dags = verify_dags(&app, &app_types);
    assert!(
        app_dags
            .iter()
            .any(|dag| dag.result_taint == TAINT_OUTER_SECRET)
    );
    assert!(
        app_dags
            .iter()
            .any(|dag| dag.ops().any(|op| op[0] == OP_FORMAT))
    );
    let lut = SkinLut::decode_one(&app);
    assert_eq!(lut.mask, (1 << 0) | (1 << 1) | (1 << 3) | (1 << 12));
    assert_eq!(lut.variants, 20);
    assert_eq!(lut.entries.len(), 320);
    assert_eq!(
        lut.parameters
            .iter()
            .map(|&(_, cases)| cases)
            .collect::<Vec<_>>(),
        [5, 4]
    );
    assert_ne!(lut.parameters[0].0 & NULLABLE_TYPE_BIT, 0);
    assert_eq!(lut.guards.len(), 9);
    for state in 0..4 {
        for rarity in 0..5 {
            for bucket in 0..16 {
                let expected = [
                    rarity == 2,
                    rarity == 3,
                    (bucket & 1 != 0) && state != 3,
                    (bucket & 2 != 0) && state != 3,
                    bucket & 4 != 0,
                    bucket & 8 != 0,
                    rarity == 3,
                    matches!(state, 1 | 2),
                    bucket & 1 != 0,
                ];
                let expected = lut
                    .guards
                    .iter()
                    .zip(expected)
                    .filter_map(|(&dag, active)| active.then_some((dag, false)))
                    .collect::<Vec<_>>();
                assert_eq!(lut.row(rarity + 5 * state, bucket), expected);
            }
        }
    }
}

struct SkinLut<'a> {
    mask: u16,
    variants: u16,
    parameters: Vec<(u16, u16)>,
    guards: Vec<u32>,
    rows: Vec<Vec<(u32, bool)>>,
    entries: &'a [[u8; 2]],
}

impl<'a> SkinLut<'a> {
    fn decode_one(bundle: &Bundle<'a>) -> Self {
        let raw = bundle.require_section(SectionKind::SkinAndKeyframe);
        let bytes = SafeBytes(raw);
        assert_eq!(bytes.u32_le(12), Some(1));
        let mut offset = 16;
        let mut owners = std::collections::BTreeMap::new();
        for _ in 0..bytes.u32_le(0).unwrap() {
            let owner = bytes.u16_le(offset).unwrap();
            let bindings = bytes.u32_le(offset + 8).unwrap() as usize;
            let records = bytes.u32_le(offset + 12).unwrap();
            offset += 16;
            let mut guards = Vec::new();
            for _ in 0..records {
                let kind = bytes.u16_le(offset).unwrap();
                let refs = usize::from(bytes.u16_le(offset + 2).unwrap());
                let words = usize::from(bytes.u16_le(offset + 18).unwrap());
                offset += 20 + refs * 4;
                if kind == fret_syntax::SyntaxKind::WhenBlock as u16 {
                    assert_eq!(words, 1);
                    guards.push(bytes.u32_le(offset).unwrap());
                }
                offset += words * 4;
            }
            offset += bindings * 20;
            assert!(owners.insert(owner, guards).is_none());
        }
        offset += bytes.u32_le(4).unwrap() as usize * 52;
        offset += bytes.u32_le(8).unwrap() as usize * 12;
        let guards = owners.remove(&bytes.u16_le(offset).unwrap()).unwrap();
        let mask = bytes.u16_le(offset + 2).unwrap();
        let variants = bytes.u16_le(offset + 4).unwrap();
        let param_count = bytes.u16_le(offset + 6).unwrap();
        let row_count = bytes.u16_le(offset + 8).unwrap();
        let entry_count = bytes.u16_le(offset + 10).unwrap();
        assert_eq!(bytes.u32_le(offset + 12), Some(0)); // First linked skin ID.
        assert!(variants <= 64 && entry_count <= 512);
        assert_eq!(
            usize::from(entry_count),
            usize::from(variants) << mask.count_ones()
        );
        offset += 16;
        let mut parameters = Vec::new();
        for _ in 0..param_count {
            parameters.push((
                bytes.u16_le(offset + 2).unwrap(),
                bytes.u16_le(offset + 4).unwrap(),
            ));
            assert_eq!(bytes.u16_le(offset + 6), Some(0));
            offset += 8;
        }
        let mut rows = Vec::new();
        for _ in 0..row_count {
            let len = bytes.u32_le(offset).unwrap();
            offset += 4;
            let mut row = Vec::new();
            for _ in 0..len {
                let dag = bytes.u32_le(offset).unwrap();
                let evaluate = bytes.u32_le(offset + 4).unwrap();
                assert!(evaluate <= 1 && guards.contains(&dag));
                row.push((dag, evaluate != 0));
                offset += 8;
            }
            assert!(!rows.contains(&row));
            rows.push(row);
        }
        let (entries, remainder) = raw[offset..].as_chunks::<2>();
        assert!(remainder.is_empty());
        assert_eq!(entries.len(), usize::from(entry_count));
        assert!(
            entries
                .iter()
                .all(|&entry| u16::from_le_bytes(entry) < row_count)
        );
        Self {
            mask,
            variants,
            parameters,
            guards,
            rows,
            entries,
        }
    }

    fn row(&self, variant: usize, bucket: usize) -> &[(u32, bool)] {
        let entry = (variant << self.mask.count_ones()) | bucket;
        &self.rows[usize::from(u16::from_le_bytes(self.entries[entry]))]
    }
}

#[test]
fn skin_lut_prunes_nested_guards_and_keeps_active_theme_reads_live() {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text("readout/fret.toml", HUD_READOUT_MANIFEST);
    fs.insert_text(
        "readout/src/readout.fret",
        r##"@fret(1)
tokens Palette as palette { active: Bool = false }
skin Highlight(mode: Bool? = null) {
    when (.hover || .invalid) && mode == null {
        opacity: 0.9
        when .invalid { bg: #fff }
        when $palette.active { radius: 1dp }
    }
    when mode ?? false { opacity: 0.8 }
}
export component App() { row(skin: Highlight) }
"##,
    );
    let output = compile(&fs, "readout", None);
    let bundle = verify_app(&output, [1, 0, 0]);
    let table = TypeTable::verify(&bundle);
    verify_dags(&bundle, &table);
    let lut = SkinLut::decode_one(&bundle);
    assert_eq!(lut.mask, 1 | (1 << 14));
    assert_eq!(lut.parameters, [(TY_BOOL_ID | NULLABLE_TYPE_BIT, 3)]);
    let [outer, inner, theme, enabled] = lut.guards[..] else {
        panic!("four skin guards expected")
    };
    assert!(lut.row(0, 3).is_empty());
    assert_eq!(lut.row(1, 2), [(enabled, false)]);
    assert!(lut.row(2, 0).is_empty());
    assert_eq!(lut.row(2, 1), [(outer, false), (theme, true)]);
    assert_eq!(
        lut.row(2, 2),
        [(outer, false), (inner, false), (theme, true)]
    );
    assert_eq!(lut.row(2, 3), lut.row(2, 2));
}

#[test]
fn imported_skin_aliases_have_the_same_bundle_references_as_declaration_names() {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text("readout/fret.toml", HUD_READOUT_MANIFEST);
    fs.insert_text(
        "readout/src/styles.fret",
        "@fret(1)\nexport(package) skin Base(selected: Bool = false) { when selected && .hover { opacity: 0.9 } }\n",
    );
    let source = |alias, skin| {
        format!(
            r#"@fret(1)
import {{ Base{alias} }} from "./styles.fret"
skin Derived {{ ...{skin}(selected: true) }}
export component App() {{ row(skin: [{skin}, {skin}(selected: true), Derived]) }}
"#
        )
    };
    fs.insert_text("readout/src/readout.fret", source("", "Base"));
    let original = compile(&fs, "readout", None);
    fs.insert_text("readout/src/readout.fret", source(" as Alias", "Alias"));
    let through_alias = compile(&fs, "readout", None);
    for output in [&original, &through_alias] {
        let bundle = verify_app(output, [1, 0, 0]);
        let types = TypeTable::verify(&bundle);
        verify_dags(&bundle, &types);
    }
    assert!(original.fretb == through_alias.fretb);
}

#[test]
fn frozen_inventory_mod_archives_and_admits_the_original_override() {
    let (fs, workspace) = inventory_workspace();
    let mod_output = compile(&fs, "workshop/obsidian", Some(&workspace));
    assert!(mod_output.abi_snapshot.is_none());
    let target_hash = blake3_128_domain(DOMAIN_PKGID, b"@phantom_rpg/hud", &[]);
    let fretb = mod_output.fretb.as_deref().unwrap();
    let pak = mod_output
        .fretpak
        .as_deref()
        .expect("inventory Mod .fretpak");
    let packed = verify_archive(pak);
    assert_eq!(packed, fretb);
    verify_inventory_mod(fretb, target_hash);
    verify_inventory_mod(packed, target_hash);

    let rebuilt = compile(&fs, "workshop/obsidian", Some(&workspace));
    assert!(
        mod_output.fretb == rebuilt.fretb,
        "Mod .fretb must be deterministic"
    );
    assert!(
        mod_output.fretpak == rebuilt.fretpak,
        "Mod .fretpak must be deterministic"
    );
}

fn verify_archive(pak: &[u8]) -> &[u8] {
    let (offset, len) = verify_fretpak_envelope(
        pak,
        MountProfile::default().max_mod_pak_bytes,
        blake3_128_domain,
        blake3_128,
    )
    .expect("valid Mod .fretpak envelope");
    let bytes = SafeBytes(pak);
    let entry_count = bytes.u32_le(12).unwrap() as usize;
    assert_eq!(
        entry_count, 2,
        "archive must contain one bundle and one PNG"
    );
    let mut found_png = false;
    for index in 1..entry_count {
        let base = FRETPAK_HEADER_LEN + index * FRETPAK_ENTRY_LEN;
        let digest = bytes.bytes16(base).unwrap();
        let asset_off = usize::try_from(bytes.u64_le(base + 16).unwrap()).unwrap();
        let asset_len = bytes.u32_le(base + 24).unwrap() as usize;
        let payload = bytes.slice(asset_off, asset_len).unwrap();
        assert_eq!(digest, blake3_128(payload));
        found_png |= payload == PNG;
    }
    assert!(found_png, "Mod archive must include the declared PNG asset");
    bytes.slice(offset, len).expect("packaged .fretb")
}

fn verify_inventory_mod(bytes: &[u8], hash: [u8; 16]) {
    let bundle = Bundle::verify(bytes, BundleRole::Mod, Some(hash));
    let declared = decode_admission(&bundle);
    assert_eq!(declared.pkg_semver, [1, 2, 0]);
    assert!(declared.has_target_range);
    assert_eq!(declared.target_min_semver, [1, 0, 0]);
    assert_eq!(declared.target_max_excl_semver, [2, 0, 0]);
    let profile = MountProfile::default();
    let used = StaticAdmissionSummary::default();
    let derived = StaticAdmissionSummary {
        texture_atlas_bytes: 4, // one decoded RGBA pixel
        ..StaticAdmissionSummary::default()
    };
    for version in [declared.target_min_semver, INVENTORY_VERSION] {
        check_mod_admission_and_semver(version, &used, &declared, &derived, &profile)
            .expect("compatible inventory Mod admitted");
    }
    assert_eq!(
        check_mod_admission_and_semver(
            declared.target_max_excl_semver,
            &used,
            &declared,
            &derived,
            &profile
        ),
        Err(LoadError::BindingOrVersionMismatch)
    );
    let overrides = bundle.require_section(SectionKind::ModOverrides);
    for part in ["slot", "badge"] {
        let key = [blake3_64(b"InventoryTransfer"), blake3_64(part.as_bytes())];
        let hashes = key
            .into_iter()
            .flat_map(u64::to_le_bytes)
            .collect::<Vec<_>>();
        assert!(
            overrides.windows(hashes.len()).any(|bytes| bytes == hashes),
            "missing override for InventoryTransfer.{part}"
        );
    }
    let table = TypeTable::verify(&bundle);
    verify_dags(&bundle, &table);
}

#[test]
fn frozen_phantom_hud_links_motion_hdr_and_localized_rich_text() {
    let mut fs = game_fs();
    fs.insert_text("workshop/phantom/fret.toml", HUD_MANIFEST);
    fs.insert_text("workshop/phantom/src/hud.fret", exemplar('C'));
    fs.insert_bytes("workshop/phantom/assets/hud-sans.ttf", metrics_font());
    fs.insert_bytes("workshop/phantom/assets/phantom/cutin.wav", CUE.to_vec());
    fs.insert_text(
        "workshop/phantom/locales/en-US.ftl",
        "hud.hold = Hold { $key } to charge { $ability }.\n",
    );

    let output = compile(&fs, "workshop/phantom", None);
    let bundle = verify_app(&output, [1, 0, 0]);
    assert!(bundle.header.uses_hdr_color);
    let bus = bundle.host_bus();
    assert_eq!(bus.header.extern_count, 4);
    assert_eq!(bus.header.action_count, 1);
    assert_eq!(bus.header.entry_port_count, 0);
    assert_eq!(
        bus.action(0).unwrap().key_hash,
        blake3_64(b"phantom.ultimate")
    );
    assert!(decode_admission(&bundle).concurrent_anim_tracks > 0);
    bundle.require_section(SectionKind::SkinAndKeyframe);
    bundle.require_section(SectionKind::I18nCatalog);
    assert!(output.usage.used_i18n_keys.contains("hud.hold"));
    let types = TypeTable::verify(&bundle);
    let dags = verify_dags(&bundle, &types);
    assert!(
        dags.iter()
            .any(|dag| dag.ops().any(|op| op[0] == OP_LOAD_I18N))
    );
    assert!(dags.iter().any(|dag| {
        dag.ops().any(|op| op[0] == OP_PURE_COLOR_OP)
            && dag
                .ops()
                .any(|op| op[0] == OP_LOAD_TOKEN && SafeBytes(&op).u16_le(2) == Some(1))
    }));
}

#[test]
fn phantom_hud_readout_checks_secret_format_rich_text_and_root_ports() {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text("readout/fret.toml", HUD_READOUT_MANIFEST);
    fs.insert_text("readout/src/readout.fret", HUD_READOUT);
    let output = compile(&fs, "readout", None);
    let bundle = verify_app(&output, [1, 0, 0]);
    let bus = bundle.host_bus();
    let ports = [
        ("acknowledged", EntryPortKind::Event),
        ("charge", EntryPortKind::CompParam),
        ("energy", EntryPortKind::Out),
        ("guest", EntryPortKind::CompParam),
        ("hidden_charge", EntryPortKind::CompParam),
        ("pilot", EntryPortKind::CompParam),
        ("tracked", EntryPortKind::CompParam),
    ];
    assert_eq!(bus.header.entry_port_count as usize, ports.len());
    for (index, (name, kind)) in ports.into_iter().enumerate() {
        let port = bus.entry_port(index).expect("readout entry port");
        assert_eq!(port.comp_name_hash, blake3_64(b"PhantomHudReadout"));
        assert_eq!(port.port_name_hash, blake3_64(name.as_bytes()));
        assert_eq!(port.port_kind, kind);
    }
    assert_eq!(bus.action(0).unwrap().flags, ACTION_FLAG_HAS_SECRET_FIELD);
    let types = TypeTable::verify(&bundle);
    let dags = verify_dags(&bundle, &types);
    let secret_ops = || {
        dags.iter()
            .filter(|dag| dag.result_taint == TAINT_OUTER_SECRET)
            .flat_map(Dag::ops)
    };
    assert!(secret_ops().any(|op| {
        op[0] == OP_FORMAT && SafeBytes(&op).u16_le(6) == Some(FMT_PRECISION_FLAG | 2)
    }));
    assert!(secret_ops().any(|op| op[0] == OP_BUILD_RICH_TEXT && op[1] & 0b010 != 0));
    assert!(secret_ops().any(|op| op[0] == OP_WRAP_SECRET));
    assert!(dags.iter().any(|dag| {
        dag.ops().any(|op| op[0] == OP_WRAP_SECRET)
            && dag.ops().any(|op| op[0] == OP_BRANCH_FALSE)
            && dag.ops().any(|op| op[0] == OP_PHI_MERGE)
    }));
    for inner in [TY_STRING_ID, TY_STRING_ID | NULLABLE_TYPE_BIT] {
        assert!(
            secret_ops().any(|op| {
                op[0] == OP_FIELD_OR_TUPLE_GET
                    && types.unwrap_secret(SafeBytes(&op).u16_le(6).unwrap()) == Some(inner)
            }),
            "missing monadic projection for inner TypeId {inner}"
        );
    }
    assert!(dags.iter().any(|dag| {
        dag.ops().any(|op| {
            op[0] == OP_FIELD_OR_TUPLE_GET
                && types.unwrap_secret(SafeBytes(&op).u16_le(6).unwrap())
                    == Some(TY_STRING_ID | NULLABLE_TYPE_BIT)
        }) && dag.ops().all(|op| op[0] != OP_BRANCH_FALSE)
    }));
}

#[test]
fn nested_generic_arguments_select_exact_rom_specializations() {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text("readout/fret.toml", HUD_READOUT_MANIFEST);
    fs.insert_text("readout/src/readout.fret", r#"@fret(1)
struct Packet<T> { value: T }
type Inbox<T> = List<Packet<T>>
fn first<T>(values: Inbox<T>) -> T = values[0].value
fn copy<T>(value: (Int, T?)) -> T? = value.1
component Read<T>(messages: Inbox<T>) {
    text(f"{first(messages)}", w: 100dp, truncate: true)
}

export component App(public_values: Inbox<String>, private_values: Inbox<Secret<String>>, fallback: (Int, String?)) {
    col {
        Read(messages: public_values)
        Read(messages: private_values)
        Read::<String>(messages: public_values)
        text(copy(fallback) ?? "idle")
    }
}
"#);
    let output = compile(&fs, "readout", None);
    let bundle = verify_app(&output, [1, 0, 0]);
    let types = TypeTable::verify(&bundle);
    let dags = verify_dags(&bundle, &types);
    assert!(
        dags.iter()
            .any(|dag| dag.result_taint == TAINT_OUTER_SECRET)
    );

    const COMPONENT: u16 = 1 << 0;
    const SECRET_TEXT_LOCK: u16 = (1 << 2) | (1 << 3) | (1 << 4) | (1 << 12) | (1 << 13);
    let rom = SafeBytes(bundle.require_section(SectionKind::TemplateRom));
    assert_eq!(rom.u32_le(0), Some(3));
    let mut offset = 16;
    let mut targets = Vec::new();
    let mut locked_owner = None;
    for _ in 0..3 {
        let owner = rom.u16_le(offset).unwrap();
        let binding_count = rom.u32_le(offset + 8).unwrap() as usize;
        let node_count = rom.u32_le(offset + 12).unwrap();
        offset += 16;
        for _ in 0..node_count {
            let refs = usize::from(rom.u16_le(offset + 2).unwrap());
            let flags = rom.u16_le(offset + 16).unwrap();
            let words = usize::from(rom.u16_le(offset + 18).unwrap());
            offset += 20 + refs * 4;
            if flags & COMPONENT != 0 && words == 1 {
                targets.push(rom.u32_le(offset).unwrap());
            }
            if flags & SECRET_TEXT_LOCK == SECRET_TEXT_LOCK {
                assert!(locked_owner.replace(u32::from(owner)).is_none());
            }
            offset += words * 4;
        }
        offset += binding_count * 20;
    }
    let [public, secret, explicitly_public] = targets.as_slice() else {
        panic!("expected three component call targets, found {targets:?}");
    };
    assert_eq!(public, explicitly_public);
    assert_ne!(public, secret);
    assert_eq!(Some(*secret), locked_owner);
}

#[test]
fn mod_theme_relocates_sparse_token_slots_and_preserves_the_enum_abi() {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text(
        "workshop/fret.toml",
        "[workspace]\nmembers = ['inventory', 'obsidian']\n",
    );
    fs.insert_text(
        "workshop/inventory/fret.toml",
        r#"
[package]
name = "@phantom_rpg/hud"
version = "1.4.2"
role = "app"
entry = "src/inventory.fret"
[exports]
"." = "src/inventory.fret"
"#,
    );
    fs.insert_text(
        "workshop/inventory/src/inventory.fret",
        r##"@fret(1)
export enum Tone { Calm, Urgent }
export tokens Hud {
    base: Color = #0b0d12
    tone: Tone = .Calm
    tint: Color = #141922
}
export component HudRoot() { row as export part panel: Skin<Paint> }
"##,
    );
    fs.insert_text(
        "workshop/obsidian/fret.toml",
        r#"
[package]
name = "patch"
version = "1.0.0"
role = "mod"
entry = "src/override.fret"
[mod]
target = "@phantom_rpg/hud"
target_version = ">=1.0, <2.0"
"#,
    );
    fs.insert_text(
        "workshop/obsidian/src/override.fret",
        r##"@fret(1)
import { Hud } from "@phantom_rpg/hud"
export theme alert for Hud { tone = .Urgent }
@mod override HudRoot { part panel { bg: $Hud.tint } }
"##,
    );
    let app = compile(&fs, "workshop/inventory", None);
    let snapshot = app.abi_snapshot.as_ref().unwrap();
    let patch = compile(&fs, "workshop/obsidian", None);
    let bundle = Bundle::verify(patch.fretb.as_deref().unwrap(), BundleRole::Mod, None);
    let table = TypeTable::verify(&bundle);
    verify_dags(&bundle, &table);
    let raw = bundle.require_section(SectionKind::TypeAndSchemaTable);
    let header = SafeBytes(raw);
    assert_eq!(header.u32_le(8), Some(0)); // No defined schemas in the patch.
    assert_eq!(header.u32_le(12), Some(2));
    let offset =
        16 + table.headers.len() * 12 + table.children.len() * 2 + table.unit_variants.len();
    let (imports, tail) = raw[offset..].as_chunks::<24>();
    assert!(tail.is_empty());
    for (index, (record, path)) in imports.iter().zip(["Hud.tone", "Hud.tint"]).enumerate() {
        let desc = fret_loader::ImportedTokenSlotDesc::decode_24b(record).unwrap();
        let host = &snapshot.exported_tokens[path];
        assert_eq!(desc.slot_path_hash, blake3_64(path.as_bytes()));
        assert_eq!(usize::from(desc.local_slot), index);
        fret_loader::verify_imported_token_slot(
            desc,
            host.slot_type_tag,
            host.type_abi_hash,
            |id| {
                let nominal = table.header(id)?;
                assert_eq!(nominal.kind, NominalTypeKind::Enum);
                assert_eq!(nominal.child_count, 2);
                assert!((0..2).all(|variant| table.is_unit_variant(nominal, variant)));
                Some(host.type_abi_hash)
            },
        )
        .unwrap();
    }
    let raw = SafeBytes(bundle.require_section(SectionKind::RawTokenTables));
    assert_eq!(raw.u32_le(0), Some(0));
    assert_eq!(raw.u32_le(4), Some(1));
    assert_eq!(raw.u16_le(20), Some(2)); // Imported slots form schema 2 in Mods.
    assert_eq!(raw.u16_le(28), Some(0)); // Sparse id for Hud.tone, which was slot 2 in the App.
    assert_eq!(
        raw.u8_at(30),
        Some(fret_loader::SLOT_TYPE_TAG_DISCRETE_ENUM)
    );
    assert_eq!(raw.u32_le(32), Some(1)); // Urgent
}
