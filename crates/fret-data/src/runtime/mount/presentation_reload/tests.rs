use std::collections::BTreeMap;

use fret_compiler::{CompileOptions, MemoryPackageFs, compile_package};
use fret_core::layout::ContainerTopology;
use fret_loader::{DOMAIN_CONTENT, MountProfile, blake3_128_domain};
use fret_render::Color;

use super::*;

fn ink_chains(inks: &InkSites) -> BTreeMap<u32, Vec<(u32, u32, u32)>> {
    inks.heads
        .iter()
        .map(|(&handle, &head)| {
            let mut readers = Vec::new();
            let (mut prev, mut next) = (NO_READER, head);
            while next != NO_READER {
                assert!(readers.len() < inks.links.len(), "cycle in slot {handle}");
                let link = &inks.links[next as usize];
                assert_eq!(link.prev, prev);
                readers.push((next, link.binding, link.dag));
                (prev, next) = (next, link.next);
            }
            assert!(!readers.is_empty());
            readers.sort_unstable();
            (handle, readers)
        })
        .collect()
}

fn assert_matches_rebuild(mount: &MountedBundle, bundle: &FretBundle) {
    assert_eq!(mount.rom.as_ref(), &rom::Templates::read(bundle).unwrap());
    let actual = &mount.presentation_sites;
    let fresh = Sites::build(mount);
    assert_eq!(actual.slots, fresh.slots);
    assert_eq!(actual.shared, fresh.shared);
    assert_eq!(actual.tokens, fresh.tokens);
    assert_eq!(actual.metrics, fresh.metrics);
    assert_eq!(actual.skins, fresh.skins);
    assert_eq!(actual.motion, fresh.motion);
    assert_eq!(actual.template_inks, fresh.template_inks);
    assert_eq!(actual.inks.bindings, fresh.inks.bindings);
    assert_eq!(actual.inks.links.len(), fresh.inks.links.len());
    assert_eq!(ink_chains(&actual.inks), ink_chains(&fresh.inks));
}

fn swap_two_ink_slots(source: &str) -> FretBundle {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text(
        "fret.toml",
        "[package]\nname = 'app'\nversion = '0.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n",
    );
    fs.insert_text("src/main.fret", source);
    let output = compile_package(&fs, "", None, &CompileOptions::default());
    let mut bytes = output
        .fretb
        .unwrap_or_else(|| panic!("{:?}", output.diagnostics));
    let profile = MountProfile::default();
    let original = FretBundle::from_fretb(&bytes, &profile).unwrap();
    let inks = original.section_entry(SectionKind::InkAndGradient).unwrap();
    let ink_start = inks.byte_offset as usize;
    assert_eq!(SafeBytes(&bytes[ink_start..]).u32_le(0), Some(2));
    let (first, second) = bytes[ink_start + 16..ink_start + 48].split_at_mut(16);
    first.swap_with_slice(second);

    let rom = rom::Templates::read(&original).unwrap();
    let section = original.section_entry(SectionKind::TemplateRom).unwrap();
    let raw = &mut bytes[section.byte_offset as usize..][..section.byte_len as usize];
    let header = SafeBytes(raw);
    let components = header.count(0).unwrap();
    let globals = header.count(12).unwrap();
    let tables = header.count(4).unwrap() + header.count(8).unwrap();
    let mut cursor = 16;
    for (count, trailing_tables) in [(components, tables), (globals, 0)] {
        for _ in 0..count {
            let header = SafeBytes(&raw[cursor..cursor + 16]);
            let owner = &rom.owners[&header.short(0).unwrap()];
            let start = cursor + 16 + owner.record_bytes;
            cursor = start + 20 * owner.bindings.len();
            for row in raw[start..cursor].as_chunks_mut::<20>().0 {
                let handle = SafeBytes(row).word(16).unwrap();
                if row[13] == 3 && InkSlotId(handle).is_static() {
                    row[16..].copy_from_slice(&(handle ^ 1).to_le_bytes());
                }
            }
        }
        cursor += trailing_tables * 24;
    }
    assert_eq!(cursor, raw.len());
    let digest = blake3_128_domain(DOMAIN_CONTENT, &bytes[..48], &bytes[64..]);
    bytes[48..64].copy_from_slice(&digest);
    FretBundle::from_fretb(&bytes, &profile).unwrap()
}

#[test]
fn ink_patches_match_a_rebuild_across_owners_and_palette_permutations() {
    let uniform = r##"@fret(1)
component Swatch() { frame(bg: #23324b, border_color: #23324b) }
component Backdrop() { frame(bg: #23324b) }
computed theme_ink: Color = #23324b
export component Main() {
    col {
        Swatch()
        Backdrop()
        frame(bg: theme_ink)
    }
}
"##;
    let grown = uniform.replacen("#23324b", "#e77c95", 2);
    let more_accent = grown.replace(
        "Backdrop() { frame(bg: #23324b)",
        "Backdrop() { frame(bg: #e77c95)",
    );
    let [original, grown, more_accent_bundle] = [uniform, grown.as_str(), more_accent.as_str()]
        .map(|source| FretBundle::compile_single_module(source).unwrap());
    let swapped = swap_two_ink_slots(&more_accent);
    assert_eq!(more_accent_bundle.constant_rows(), swapped.constant_rows());
    let swapped_rom = rom::Templates::read(&swapped).unwrap();
    let global = swapped_rom.globals[0];
    assert_ne!(
        rom::Templates::read(&more_accent_bundle).unwrap().owners[&global].bindings,
        swapped_rom.owners[&global].bindings
    );

    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let options = BundleMountOptions::default();
    let mut mount = original
        .mount("Main", &mut tree, &mut store, options)
        .unwrap();
    let rom_address = Arc::as_ptr(&mount.rom);
    for (bundle, affected) in [
        (&grown, 1),
        (&more_accent_bundle, 1),
        (&swapped, 0),
        (&more_accent_bundle, 0),
        (&original, 2),
    ] {
        mount
            .reload(bundle, "Main", &mut tree, &mut store, options)
            .unwrap();
        assert_eq!(Arc::as_ptr(&mount.rom), rom_address);
        assert_eq!(mount.last_flush_node_count(), affected);
        assert_matches_rebuild(&mount, bundle);
    }
}

#[test]
fn pool_edits_reach_the_skin_and_keyframe_readers_of_unchanged_handles() {
    let source = r##"@fret(1)
component Primer() {
    col {
        frame(bg: #23324b)
        frame(bg: #e77c95)
    }
}
skin Readout { bg: #23324b }
keyframes pulse { from { bg: #23324b } to { bg: #23324b } }
export component Main() {
    col {
        Primer()
        frame &sample(skin: Readout)
        frame &signal @animation(track: "pulse", frames: pulse, duration: 1s, curve: .linear, fill: .both)
    }
}
"##;
    let resized = source
        .replace("#23324b", "#3a6b8c")
        .replace("#e77c95", "#3a6b8c");
    let skin_edit = source.replace(
        "skin Readout { bg: #23324b }",
        "skin Readout { bg: #e77c95 }",
    );
    let [original, resized, skin_edit] = [source, resized.as_str(), skin_edit.as_str()]
        .map(|source| FretBundle::compile_single_module(source).unwrap());
    assert_ne!(
        original.section(SectionKind::TemplateRom),
        resized.section(SectionKind::TemplateRom)
    );
    assert_eq!(
        original.section(SectionKind::SkinAndKeyframe),
        resized.section(SectionKind::SkinAndKeyframe)
    );
    assert_ne!(
        original.section(SectionKind::SkinAndKeyframe),
        skin_edit.section(SectionKind::SkinAndKeyframe)
    );

    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let options = BundleMountOptions::default();
    let mut mount = original
        .mount("Main", &mut tree, &mut store, options)
        .unwrap();
    let sample = mount.named_node("sample").unwrap();
    let signal = mount.named_node("signal").unwrap();
    let rom_address = Arc::as_ptr(&mount.rom);
    assert!(tree.tick_animations(0.25));
    mount
        .reload(&resized, "Main", &mut tree, &mut store, options)
        .unwrap();
    assert_eq!(Arc::as_ptr(&mount.rom), rom_address);
    assert_eq!(mount.last_flush_node_count(), 4);
    assert_matches_rebuild(&mount, &resized);
    let blue = Color::from_srgb8(0x3a, 0x6b, 0x8c, 0xff);
    assert_eq!(tree.style(sample).unwrap().background, blue);
    assert!(tree.tick_animations(0.25));
    assert_eq!(tree.style(signal).unwrap().background, blue);

    assert!(
        mount
            .prepare_presentation_reload(&skin_edit, "Main", &tree, &store, options)
            .is_none()
    );
    mount
        .reload(&skin_edit, "Main", &mut tree, &mut store, options)
        .unwrap();
    assert_matches_rebuild(&mount, &skin_edit);
    assert_eq!(
        tree.style(sample).unwrap().background,
        Color::from_srgb8(0xe7, 0x7c, 0x95, 0xff)
    );
}

#[test]
fn palette_patching_rejects_non_ink_rom_and_gradient_edits() {
    let source = r##"@fret(1)
export component Main() {
    col {
        frame &accent(bg: #23324b)
        row { frame(bg: #23324b) }
        row &body { frame(bg: linear_gradient(90deg, [(#ff0000, 0%), (#0000ff, 100%)])) }
    }
}
"##;
    let gradient = source
        .replace("#ff0000", "#00ff00")
        .replacen("#23324b", "#e77c95", 1);
    let non_ink = source.replace("row &body", "col &body");
    let [original, gradient, non_ink] = [source, gradient.as_str(), non_ink.as_str()]
        .map(|source| FretBundle::compile_single_module(source).unwrap());
    let options = BundleMountOptions::default();
    for (next, topology, color) in [
        (
            &gradient,
            ContainerTopology::Row,
            Color::from_srgb8(0xe7, 0x7c, 0x95, 0xff),
        ),
        (
            &non_ink,
            ContainerTopology::Col,
            Color::from_srgb8(0x23, 0x32, 0x4b, 0xff),
        ),
    ] {
        let (mut tree, mut store) = (UiTree::new(), DataStore::new());
        let mut mount = original
            .mount("Main", &mut tree, &mut store, options)
            .unwrap();
        assert!(mount.same_linkage(next));
        assert_ne!(
            mount.bundle.section(SectionKind::TemplateRom),
            next.section(SectionKind::TemplateRom)
        );
        assert!(
            mount
                .prepare_presentation_reload(next, "Main", &tree, &store, options)
                .is_none()
        );
        mount
            .reload(next, "Main", &mut tree, &mut store, options)
            .unwrap();
        assert_matches_rebuild(&mount, next);
        assert_eq!(
            tree.style(mount.named_node("accent").unwrap())
                .unwrap()
                .background,
            color
        );
        let body = mount.named_node("body").unwrap();
        assert_eq!(tree.style(body).unwrap().topology, Some(topology));
    }
}

#[test]
fn solid_ink_patching_preserves_a_shared_rom_snapshot() {
    let source = r##"@fret(1)
export component Main() {
    col {
        frame(bg: #23324b)
        frame(bg: #23324b)
    }
}
"##;
    let edited = source.replacen("#23324b", "#e77c95", 1);
    let [original, edited] =
        [source, edited.as_str()].map(|source| FretBundle::compile_single_module(source).unwrap());
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let options = BundleMountOptions::default();
    let mut mount = original
        .mount("Main", &mut tree, &mut store, options)
        .unwrap();
    let snapshot = Arc::clone(&mount.rom);
    assert!(
        mount
            .prepare_presentation_reload(&edited, "Main", &tree, &store, options)
            .is_none()
    );
    mount
        .reload(&edited, "Main", &mut tree, &mut store, options)
        .unwrap();
    assert_eq!(snapshot.as_ref(), &rom::Templates::read(&original).unwrap());
    assert_matches_rebuild(&mount, &edited);

    mount
        .reload(&original, "Main", &mut tree, &mut store, options)
        .unwrap();
    assert!(
        mount
            .presentation_sites
            .reverse_ink_edit
            .as_ref()
            .is_some_and(|reverse| reverse.previous.matches(&edited))
    );
    let snapshot = Arc::clone(&mount.rom);
    assert!(
        mount
            .prepare_presentation_reload(&edited, "Main", &tree, &store, options)
            .is_none()
    );
    mount
        .reload(&edited, "Main", &mut tree, &mut store, options)
        .unwrap();
    assert_eq!(snapshot.as_ref(), &rom::Templates::read(&original).unwrap());
    assert_matches_rebuild(&mount, &edited);
}
