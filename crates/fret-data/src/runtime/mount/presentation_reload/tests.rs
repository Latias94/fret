use fret_compiler::{CompileOptions, MemoryPackageFs, compile_package};
use fret_core::layout::ContainerTopology;
use fret_loader::{DOMAIN_CONTENT, MountProfile, blake3_128_domain};
use fret_render::Color;

use super::*;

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
            .is_some()
    );
    mount
        .reload(&edited, "Main", &mut tree, &mut store, options)
        .unwrap();
    assert_eq!(mount.last_flush_node_count(), 1);
    assert!(!Arc::ptr_eq(&mount.rom, &snapshot));
    assert_eq!(snapshot.as_ref(), &rom::Templates::read(&original).unwrap());
    assert_matches_rebuild(&mount, &edited);

    drop(snapshot);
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
            .is_some()
    );
    mount
        .reload(&edited, "Main", &mut tree, &mut store, options)
        .unwrap();
    assert_eq!(mount.last_flush_node_count(), 1);
    assert!(!Arc::ptr_eq(&mount.rom, &snapshot));
    assert_eq!(snapshot.as_ref(), &rom::Templates::read(&original).unwrap());
    assert_matches_rebuild(&mount, &edited);
}

#[test]
fn equal_prefix_pool_shrink_rejects_dangling_tail_handle() {
    let two_inks = r##"@fret(1)
export component Main() {
    col {
        frame &first(bg: #23324b)
        frame &second(bg: #e77c95)
        frame &third(bg: #e77c95)
    }
}
"##;
    let mut fs = MemoryPackageFs::new();
    fs.insert_text(
        "fret.toml",
        "[package]\nname = 'app'\nversion = '0.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n",
    );
    fs.insert_text("src/main.fret", two_inks);
    let output = compile_package(&fs, "", None, &CompileOptions::default());
    let mut bytes = output
        .fretb
        .unwrap_or_else(|| panic!("{:?}", output.diagnostics));
    let profile = MountProfile::default();
    let original = FretBundle::from_fretb(&bytes, &profile).unwrap();

    // Shrink InkAndGradient from 2 solid inks to 1 while updating only ONE of the two slot-1 bindings.
    let inks = original.section_entry(SectionKind::InkAndGradient).unwrap();
    let ink_start = inks.byte_offset as usize;
    let ink_len = inks.byte_len as usize;
    assert_eq!(SafeBytes(&bytes[ink_start..]).u32_le(0), Some(2));
    // Rewrite one binding in TemplateRom from handle 1 -> 0, leaving the second binding dangling on slot 1.
    let rom = rom::Templates::read(&original).unwrap();
    let rom_entry = original.section_entry(SectionKind::TemplateRom).unwrap();
    let rom_start = rom_entry.byte_offset as usize;
    let rom_len = rom_entry.byte_len as usize;
    let mut patched_one = false;
    {
        let raw = &mut bytes[rom_start..rom_start + rom_len];
        let header = SafeBytes(raw);
        let components = header.count(0).unwrap();
        let mut cursor = 16;
        for _ in 0..components {
            let header = SafeBytes(&raw[cursor..cursor + 16]);
            let owner = &rom.owners[&header.short(0).unwrap()];
            let start = cursor + 16 + owner.record_bytes;
            cursor = start + 20 * owner.bindings.len();
            for row in raw[start..cursor].as_chunks_mut::<20>().0 {
                let handle = SafeBytes(row).word(16).unwrap();
                if row[13] == 3 && handle == 1 && !patched_one {
                    row[16..].copy_from_slice(&0u32.to_le_bytes());
                    patched_one = true;
                }
            }
        }
    }
    assert!(patched_one);
    // Truncate InkAndGradient section by removing the 2nd 16-byte RGBA entry and updating count + section directory.
    let mut shrunk = Vec::with_capacity(bytes.len() - 16);
    shrunk.extend_from_slice(&bytes[..ink_start + ink_len - 16]);
    shrunk.extend_from_slice(&bytes[ink_start + ink_len..]);
    shrunk[ink_start..ink_start + 4].copy_from_slice(&1u32.to_le_bytes());
    let total_len = SafeBytes(&shrunk).u32_le(12).unwrap() - 16;
    shrunk[12..16].copy_from_slice(&total_len.to_le_bytes());
    let section_count = SafeBytes(&shrunk).u16_le(10).unwrap() as usize;
    for index in 0..section_count {
        let off = 64 + index * 16;
        let kind = SafeBytes(&shrunk).u16_le(off).unwrap();
        let byte_offset = SafeBytes(&shrunk).u32_le(off + 8).unwrap() as usize;
        let byte_len = SafeBytes(&shrunk).u32_le(off + 12).unwrap();
        if kind == SectionKind::InkAndGradient as u16 {
            shrunk[off + 4..off + 8].copy_from_slice(&1u32.to_le_bytes());
            shrunk[off + 12..off + 16].copy_from_slice(&(byte_len - 16).to_le_bytes());
        } else if byte_offset > ink_start {
            shrunk[off + 8..off + 12].copy_from_slice(&((byte_offset - 16) as u32).to_le_bytes());
        }
    }
    let digest = blake3_128_domain(DOMAIN_CONTENT, &shrunk[..48], &shrunk[64..]);
    shrunk[48..64].copy_from_slice(&digest);
    let malformed = FretBundle::from_fretb(&shrunk, &profile).unwrap();

    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let options = BundleMountOptions::default();
    let mut mount = original
        .mount("Main", &mut tree, &mut store, options)
        .unwrap();
    assert!(
        mount
            .prepare_presentation_reload(&malformed, "Main", &tree, &store, options)
            .is_none()
    );
    assert!(
        mount
            .reload(&malformed, "Main", &mut tree, &mut store, options)
            .is_err()
    );
    assert_eq!(mount.pool_watermark().static_ink_base, 2);
    assert_matches_rebuild(&mount, &original);
}

#[test]
fn publish_presentation_reload_is_atomic_when_a_node_disappears() {
    let source = r##"@fret(1)
export component Main() {
    col {
        frame &accent(bg: #23324b)
        frame &peer(bg: #23324b)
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
    let accent = mount.named_node("accent").unwrap();
    let prepared = mount
        .prepare_presentation_reload(&edited, "Main", &tree, &store, options)
        .unwrap();
    let rom_before = Arc::as_ptr(&mount.rom);
    let base_before = mount.pool_watermark().static_ink_base;
    assert!(tree.remove_subtree(accent));
    assert!(
        mount
            .publish_presentation_reload(prepared, &mut tree, &mut store)
            .is_err()
    );
    assert_eq!(Arc::as_ptr(&mount.rom), rom_before);
    assert_eq!(mount.pool_watermark().static_ink_base, base_before);
    assert!(mount.bundle.same_image(&original));
    assert_eq!(
        mount.rom.as_ref(),
        &rom::Templates::read(&original).unwrap()
    );
}
