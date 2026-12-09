#![forbid(unsafe_code)]

use fret_loader::*;

fn fake_digest_parts(domain: &[u8; 16], prefix: &[u8], body: &[u8]) -> [u8; 16] {
    let mut acc = [0u8; 16];
    for (i, &b) in domain.iter().chain(prefix).chain(body).enumerate() {
        acc[i & 15] = acc[i & 15].wrapping_add(b.wrapping_mul((i as u8).wrapping_add(1)));
    }
    acc
}

fn fake_digest_payload(payload: &[u8]) -> [u8; 16] {
    fake_digest_parts(b"payload-digest\0\0", payload, &[])
}

fn build_fretb(
    role: BundleRole,
    flags: u8,
    binding_hash: [u8; 16],
    sections: &[(SectionKind, u32, &[u8])],
    sig_tail: Option<[u8; 64]>,
) -> Vec<u8> {
    let dir_end = FRETB_HEADER_LEN + sections.len() * SECTION_ENTRY_LEN;
    let mut body = vec![0u8; sections.len() * SECTION_ENTRY_LEN];

    let mut cursor = dir_end;
    for (i, &(kind, elem_cnt, payload)) in sections.iter().enumerate() {
        let aligned = align16(cursor).unwrap();
        body.resize(aligned - FRETB_HEADER_LEN, 0);
        let sec_off = aligned as u32;
        let sec_len = payload.len() as u32;
        body.extend_from_slice(payload);
        cursor = aligned + payload.len();

        let ent = i * SECTION_ENTRY_LEN;
        body[ent..ent + 2].copy_from_slice(&(kind as u16).to_le_bytes());
        body[ent + 2..ent + 4].copy_from_slice(&EXPECTED_SECTION_VERSION.to_le_bytes());
        body[ent + 4..ent + 8].copy_from_slice(&elem_cnt.to_le_bytes());
        body[ent + 8..ent + 12].copy_from_slice(&sec_off.to_le_bytes());
        body[ent + 12..ent + 16].copy_from_slice(&sec_len.to_le_bytes());
    }
    let total_byte_len = align16(cursor).unwrap();
    body.resize(total_byte_len - FRETB_HEADER_LEN, 0);

    let mut file = vec![0u8; FRETB_HEADER_LEN];
    file[0..8].copy_from_slice(&FRETB_MAGIC);
    file[8] = role as u8;
    file[9] = flags;
    file[10..12].copy_from_slice(&(sections.len() as u16).to_le_bytes());
    file[12..16].copy_from_slice(&(total_byte_len as u32).to_le_bytes());
    file[16..32].copy_from_slice(&binding_hash);
    file[32..48].copy_from_slice(&[0xAB; 16]);
    let digest = fake_digest_parts(DOMAIN_CONTENT, &file[0..48], &body);
    file[48..64].copy_from_slice(&digest);
    file.extend_from_slice(&body);
    if let Some(sig) = sig_tail {
        file.extend_from_slice(&sig);
    }
    file
}

#[test]
fn fretb_envelope_valid_signed_and_tamper_rejected() {
    let profile = MountProfile::default();
    let host_hash = [0x42; 16];
    let admission = [0u8; STATIC_ADMISSION_LEN];
    let dummy_bus = [0u8; HOST_BUS_HEADER_LEN];
    let valid_app = build_fretb(
        BundleRole::App,
        0,
        host_hash,
        &[
            (SectionKind::StaticAdmission, 1, &admission),
            (SectionKind::StringAndSymPool, 1, b"hello"),
            (SectionKind::HostBusBindings, 0, &dummy_bus),
            (SectionKind::TemplateRom, 1, &[1, 2, 3, 4]),
        ],
        None,
    );

    let (hdr, entries) = verify_fretb_envelope(
        &valid_app,
        Some(host_hash),
        &profile,
        fake_digest_parts,
        |_, _| true,
    )
    .expect("valid app bundle should pass");
    assert_eq!(hdr.role, BundleRole::App);
    assert!(!hdr.signature_verified);
    assert_eq!(hdr.section_count, 4);
    assert_eq!(entries[1].unwrap().slice(&valid_app), Some(&b"hello"[..]));

    // Binding hash mismatch -> E609
    assert_eq!(
        verify_fretb_envelope(
            &valid_app,
            Some([0x99; 16]),
            &profile,
            fake_digest_parts,
            |_, _| true
        ),
        Err(LoadError::BindingOrVersionMismatch)
    );

    // Padding smuggling (non-zero byte in alignment gap after "hello") -> E608
    let mut padded_tamper = valid_app.clone();
    let str_ent = entries[1].unwrap();
    let pad_pos = (str_ent.byte_offset + str_ent.byte_len) as usize;
    padded_tamper[pad_pos] = 0x01;
    // Recompute content digest so only the zero-padding invariant catches it
    let new_digest = fake_digest_parts(DOMAIN_CONTENT, &padded_tamper[0..48], &padded_tamper[64..]);
    padded_tamper[48..64].copy_from_slice(&new_digest);
    assert_eq!(
        verify_fretb_envelope(
            &padded_tamper,
            Some(host_hash),
            &profile,
            fake_digest_parts,
            |_, _| true
        ),
        Err(LoadError::InvalidHeaderOrDigest)
    );

    // Mod carrying HostBusBindings -> E610
    let bad_mod = build_fretb(
        BundleRole::Mod,
        0,
        host_hash,
        &[
            (SectionKind::StaticAdmission, 1, &admission),
            (SectionKind::StringAndSymPool, 1, b"mod"),
            (SectionKind::HostBusBindings, 0, &dummy_bus),
            (SectionKind::ModOverrides, 1, &[1]),
        ],
        None,
    );
    assert_eq!(
        verify_fretb_envelope(
            &bad_mod,
            Some(host_hash),
            &profile,
            fake_digest_parts,
            |_, _| true
        ),
        Err(LoadError::ModForbiddenBinarySection)
    );

    // Mod setting USES_HDR_COLOR without profile grant -> E613
    let hdr_mod = build_fretb(
        BundleRole::Mod,
        0b10,
        host_hash,
        &[
            (SectionKind::StaticAdmission, 1, &admission),
            (SectionKind::StringAndSymPool, 1, b"mod"),
            (SectionKind::ModOverrides, 1, &[1]),
        ],
        None,
    );
    assert_eq!(
        verify_fretb_envelope(
            &hdr_mod,
            Some(host_hash),
            &profile,
            fake_digest_parts,
            |_, _| true
        ),
        Err(LoadError::ModPolicyOrBoundsViolation)
    );

    // Signed Mod verified against domain-separated 80 B message -> ok, bad sig -> E614
    let sig = [0x77; 64];
    let signed_mod = build_fretb(
        BundleRole::Mod,
        0b01,
        host_hash,
        &[
            (SectionKind::StaticAdmission, 1, &admission),
            (SectionKind::StringAndSymPool, 1, b"mod"),
            (SectionKind::ModOverrides, 1, &[1]),
        ],
        Some(sig),
    );
    let strict_profile = MountProfile {
        require_ed25519_signature: true,
        ..profile
    };
    let (shdr, _) = verify_fretb_envelope(
        &signed_mod,
        Some(host_hash),
        &strict_profile,
        fake_digest_parts,
        |msg, s| &msg[..16] == DOMAIN_ED25519 && msg[16..80] == signed_mod[0..64] && s == &sig,
    )
    .expect("valid signed mod should pass");
    assert!(shdr.signature_verified);
    assert_eq!(
        verify_fretb_envelope(
            &signed_mod,
            Some(host_hash),
            &strict_profile,
            fake_digest_parts,
            |_, _| false
        ),
        Err(LoadError::SignatureRequiredOrInvalid)
    );
}

#[test]
fn fretpak_envelope_valid_and_anti_poisoning() {
    let payload0 = b"FRETB_BUNDLE_BYTES_1234";
    let payload1 = b"PNG_ASSET";
    let d0 = fake_digest_payload(payload0);
    let d1 = fake_digest_payload(payload1);

    let dir_end = FRETPAK_HEADER_LEN + 2 * FRETPAK_ENTRY_LEN;
    let off0 = align16(dir_end).unwrap();
    let off1 = align16(off0 + payload0.len()).unwrap();
    let total = align16(off1 + payload1.len()).unwrap();

    let mut pak = vec![0u8; total];
    pak[0..8].copy_from_slice(&FRETPAK_MAGIC);
    pak[8..10].copy_from_slice(&1u16.to_le_bytes());
    pak[12..16].copy_from_slice(&2u32.to_le_bytes());
    pak[16..24].copy_from_slice(&(total as u64).to_le_bytes());

    // Entry 0: bundle (kind 0)
    let e0 = FRETPAK_HEADER_LEN;
    pak[e0..e0 + 16].copy_from_slice(&d0);
    pak[e0 + 16..e0 + 24].copy_from_slice(&(off0 as u64).to_le_bytes());
    pak[e0 + 24..e0 + 28].copy_from_slice(&(payload0.len() as u32).to_le_bytes());
    pak[e0 + 28] = 0;

    // Entry 1: asset (kind 1)
    let e1 = FRETPAK_HEADER_LEN + FRETPAK_ENTRY_LEN;
    pak[e1..e1 + 16].copy_from_slice(&d1);
    pak[e1 + 16..e1 + 24].copy_from_slice(&(off1 as u64).to_le_bytes());
    pak[e1 + 24..e1 + 28].copy_from_slice(&(payload1.len() as u32).to_le_bytes());
    pak[e1 + 28] = 1;

    let dir_digest = fake_digest_parts(
        DOMAIN_FRETPAK,
        &pak[0..32],
        &pak[FRETPAK_HEADER_LEN..dir_end],
    );
    pak[32..48].copy_from_slice(&dir_digest);
    pak[off0..off0 + payload0.len()].copy_from_slice(payload0);
    pak[off1..off1 + payload1.len()].copy_from_slice(payload1);

    let span = verify_fretpak_envelope(
        &pak,
        MountProfile::default().max_mod_pak_bytes,
        fake_digest_parts,
        fake_digest_payload,
    )
    .expect("valid fretpak should pass");
    assert_eq!(span, (off0, payload0.len()));

    // Tampered bundle payload fails entry 0 digest check
    let mut bad = pak.clone();
    bad[off0] ^= 0xFF;
    assert_eq!(
        verify_fretpak_envelope(
            &bad,
            MountProfile::default().max_mod_pak_bytes,
            fake_digest_parts,
            fake_digest_payload
        ),
        Err(LoadError::InvalidHeaderOrDigest)
    );
}

#[test]
fn host_bus_bindings_five_tables_including_entry_ports() {
    let mut sec = vec![0u8; HOST_BUS_HEADER_LEN + 5 * HOST_BUS_RECORD_LEN];
    // 1 entry in each of the 5 tables
    for i in 0..5 {
        sec[i * 4..i * 4 + 4].copy_from_slice(&1u32.to_le_bytes());
    }
    let mut off = HOST_BUS_HEADER_LEN;
    // 1) ExternSlotDesc
    sec[off..off + 8].copy_from_slice(&0x11u64.to_le_bytes());
    sec[off + 24..off + 26].copy_from_slice(&8u16.to_le_bytes()); // byte_align = 8
    sec[off + 26..off + 28]
        .copy_from_slice(&(EXTERN_FLAG_READONLY | EXTERN_FLAG_IS_OUTER_SECRET).to_le_bytes());
    off += HOST_BUS_RECORD_LEN;
    // 2) ActionDesc
    sec[off..off + 8].copy_from_slice(&0x22u64.to_le_bytes());
    sec[off + 24..off + 28].copy_from_slice(&ACTION_FLAG_HAS_SECRET_FIELD.to_le_bytes());
    off += HOST_BUS_RECORD_LEN;
    // 3) ControlWrapDesc
    sec[off..off + 8].copy_from_slice(&0x33u64.to_le_bytes());
    sec[off + 20..off + 24].copy_from_slice(&CONTROL_WRAP_FLAG_ACCEPTS_SECRET.to_le_bytes());
    off += HOST_BUS_RECORD_LEN;
    // 4) MaterialParamLayout (32 B, 16 B aligned)
    sec[off..off + 8].copy_from_slice(&0x44u64.to_le_bytes());
    sec[off + 16..off + 20].copy_from_slice(&32u32.to_le_bytes());
    off += HOST_BUS_RECORD_LEN;
    // 5) EntryPortDesc (CompParam, REQUIRED | INOUT)
    sec[off..off + 8].copy_from_slice(&0x55u64.to_le_bytes());
    sec[off + 8..off + 16].copy_from_slice(&0x66u64.to_le_bytes());
    sec[off + 16..off + 24].copy_from_slice(&0x77u64.to_le_bytes());
    sec[off + 24] = EntryPortKind::CompParam as u8;
    sec[off + 25] = ENTRY_PORT_FLAG_REQUIRED | ENTRY_PORT_FLAG_INOUT;
    sec[off + 26..off + 28].copy_from_slice(&7u16.to_le_bytes());

    let verified = verify_host_bus_bindings(&sec).expect("valid 5-table host bus");
    assert_eq!(verified.extern_slot(0).unwrap().key_hash, 0x11);
    assert_eq!(verified.action(0).unwrap().key_hash, 0x22);
    assert_eq!(verified.control_wrap(0).unwrap().controller_tag_hash, 0x33);
    assert_eq!(verified.material(0).unwrap().byte_size, 32);
    let port = verified.entry_port(0).unwrap();
    assert_eq!(port.port_kind, EntryPortKind::CompParam);
    assert_eq!(port.port_id, 7);

    // Event port with INOUT flag -> rejected
    let mut bad_port = sec.clone();
    bad_port[off + 24] = EntryPortKind::Event as u8;
    assert_eq!(
        verify_host_bus_bindings(&bad_port),
        Err(LoadError::InvalidHeaderOrDigest)
    );

    // Material > 64 B -> rejected
    let mut bad_mat = sec.clone();
    bad_mat[HOST_BUS_HEADER_LEN + 3 * HOST_BUS_RECORD_LEN + 16
        ..HOST_BUS_HEADER_LEN + 3 * HOST_BUS_RECORD_LEN + 20]
        .copy_from_slice(&80u32.to_le_bytes());
    assert_eq!(
        verify_host_bus_bindings(&bad_mat),
        Err(LoadError::InvalidHeaderOrDigest)
    );

    // Conflicting OUTER_SECRET + CONTAINS_SECRET on Extern -> rejected
    let mut bad_ext = sec;
    bad_ext[HOST_BUS_HEADER_LEN + 26..HOST_BUS_HEADER_LEN + 28].copy_from_slice(
        &(EXTERN_FLAG_IS_OUTER_SECRET | EXTERN_FLAG_CONTAINS_SECRET).to_le_bytes(),
    );
    assert_eq!(
        verify_host_bus_bindings(&bad_ext),
        Err(LoadError::InvalidHeaderOrDigest)
    );
}

#[test]
fn gradient_bg_image_and_text_style_verify_and_relocate() {
    let reloc = PoolRelocationBase {
        static_ink_base: 10,
        static_grad_base: 20,
        asset_base: 30,
        font_base: 40,
        calc_base: 50,
        ..PoolRelocationBase::default()
    };
    let resolve_tok = |s: u8, slot: u16| Some((s + 5, slot + 100));

    // Valid 2-stop gradient
    let mut g = [0u8; GRADIENT_TEMPLATE_LEN];
    g[0] = 0; // linear
    g[1] = 2; // 2 stops
    g[2..4].copy_from_slice(&1u16.to_le_bytes()); // OKLAB_INTERP
    g[16..20].copy_from_slice(&InkSlotId::from_static_rgba(2).0.to_le_bytes());
    g[20..24].copy_from_slice(&InkSlotId::from_token(2, 3).0.to_le_bytes());
    g[48..52].copy_from_slice(&0.0f32.to_bits().to_le_bytes());
    g[52..56].copy_from_slice(&1.0f32.to_bits().to_le_bytes());

    let decoded_g =
        GradientTemplateDesc::decode_verify_and_relocate(&g, 8, &reloc, resolve_tok).unwrap();
    assert_eq!(decoded_g.stops_ink[0], InkSlotId::from_static_rgba(12));
    assert_eq!(decoded_g.stops_ink[1], InkSlotId::from_token(7, 103));

    // Nested gradient stop forbidden
    let mut bad_g = g;
    bad_g[16..20].copy_from_slice(&InkSlotId::from_gradient(0, false).0.to_le_bytes());
    assert_eq!(
        GradientTemplateDesc::decode_verify_and_relocate(&bad_g, 8, &reloc, resolve_tok),
        Err(LoadError::ModPolicyOrBoundsViolation)
    );

    // Valid BgImageTemplateDesc
    let mut bg = [0u8; BG_IMAGE_TEMPLATE_LEN];
    bg[0..4].copy_from_slice(&2u32.to_le_bytes());
    bg[4..8].copy_from_slice(&InkSlotId::from_static_rgba(1).0.to_le_bytes());
    bg[8] = 1; // fit
    bg[9] = 2; // repeat
    bg[10] = 1; // sampling
    bg[16..20].copy_from_slice(&4.0f32.to_bits().to_le_bytes());
    let decoded_bg =
        BgImageTemplateDesc::decode_verify_and_relocate(&bg, 5, 8, &reloc, resolve_tok).unwrap();
    assert_eq!(decoded_bg.asset_id, 32);
    assert_eq!(decoded_bg.tint, InkSlotId::from_static_rgba(11));

    // TextStyleTokenSlots anti-micro-font check (0.01px rejected for Mod, 14px ok)
    let mut slots = [[0u32; 4]; 4];
    slots[0][0] = (1 << 0) | (1 << 1) | (1 << 2) | (1 << 3);
    slots[0][1] = 1; // local font 1
    slots[0][2] = 600; // font_weight = 600
    slots[1][0] = LEN_TAG_PX;
    slots[1][1] = 14.0f32.to_bits();
    slots[1][2] = 1.4f32.to_bits();
    let ts = TextStyleTokenSlots::decode_verify_and_relocate(
        slots,
        4,
        4,
        &reloc,
        BundleRole::Mod,
        Some,
        |_| Some((false, false)),
    )
    .unwrap();
    assert_eq!(ts.font_family_id, 41);

    slots[1][1] = 0.01f32.to_bits();
    assert_eq!(
        TextStyleTokenSlots::decode_verify_and_relocate(
            slots,
            4,
            4,
            &reloc,
            BundleRole::Mod,
            Some,
            |_| Some((false, false)),
        ),
        Err(LoadError::ModPolicyOrBoundsViolation)
    );
}

#[test]
fn flat_expr_dag_directory_and_imported_slot_decode() {
    // 1 DAG with 2 ops: 16 B header + 16 B desc + 16 B ops = 48 B
    let mut sec = vec![0u8; 48];
    sec[0..4].copy_from_slice(&1u32.to_le_bytes()); // dag_count = 1
    sec[4..8].copy_from_slice(&2u32.to_le_bytes()); // total_ops = 2
    // DagDesc[0]: op_offset = 0, op_len = 2, exp_ty = TY_BOOL_ID, exp_taint = PUBLIC, owner = ModSkin (3)
    sec[16..20].copy_from_slice(&0u32.to_le_bytes());
    sec[20..22].copy_from_slice(&2u16.to_le_bytes());
    sec[22..24].copy_from_slice(&TY_BOOL_ID.to_le_bytes());
    sec[24] = TAINT_PUBLIC;
    sec[25] = DagOwnerKind::ModSkin as u8;

    assert_eq!(
        verify_flat_expr_dag_directory(&sec, BundleRole::Mod),
        Ok((1, 32))
    );
    // Role mismatch (App with ModSkin owner) -> E610
    assert_eq!(
        verify_flat_expr_dag_directory(&sec, BundleRole::App),
        Err(LoadError::ModForbiddenBinarySection)
    );
    // Orphan op (total_ops = 3 while desc only uses 2) -> E611
    let mut orphan = vec![0u8; 56];
    orphan[..48].copy_from_slice(&sec);
    orphan[4..8].copy_from_slice(&3u32.to_le_bytes());
    assert_eq!(
        verify_flat_expr_dag_directory(&orphan, BundleRole::Mod),
        Err(LoadError::InvalidExprDagTopology)
    );

    // ImportedTokenSlotDesc::decode_24b round-trip
    let mut raw_imp = [0u8; IMPORTED_TOKEN_SLOT_DESC_LEN];
    raw_imp[0..8].copy_from_slice(&0x1234_5678u64.to_le_bytes());
    raw_imp[8..16].copy_from_slice(&0xABCD_EF01u64.to_le_bytes());
    raw_imp[16..18].copy_from_slice(&4u16.to_le_bytes());
    raw_imp[18] = SLOT_TYPE_TAG_DISCRETE_ENUM;
    raw_imp[20..22].copy_from_slice(&35u16.to_le_bytes());
    let dec = ImportedTokenSlotDesc::decode_24b(&raw_imp).unwrap();
    assert_eq!(dec.slot_path_hash, 0x1234_5678);
    assert_eq!(dec.type_abi_hash, 0xABCD_EF01);
    assert_eq!(dec.local_slot, 4);
    assert_eq!(dec.local_type_id, 35);
    assert_eq!(
        verify_imported_token_slot(dec, SLOT_TYPE_TAG_DISCRETE_ENUM, 0xABCD_EF01, |id| {
            (id == 35).then_some(0xABCD_EF01)
        }),
        Ok(())
    );
}

#[test]
fn load_error_diagnostic_codes_match_spec() {
    assert_eq!(LoadError::InvalidHeaderOrDigest.diagnostic_code(), "E608");
    assert_eq!(
        LoadError::BindingOrVersionMismatch.diagnostic_code(),
        "E609"
    );
    assert_eq!(
        LoadError::ModForbiddenBinarySection.diagnostic_code(),
        "E610"
    );
    assert_eq!(LoadError::InvalidExprDagTopology.diagnostic_code(), "E611");
    assert_eq!(LoadError::TokenAbiMismatch.diagnostic_code(), "E612");
    assert_eq!(
        LoadError::ModPolicyOrBoundsViolation.diagnostic_code(),
        "E613"
    );
    assert_eq!(
        LoadError::SignatureRequiredOrInvalid.diagnostic_code(),
        "E614"
    );
    assert_eq!(LoadError::QuotaExceededFailClosed.diagnostic_code(), "W603");
    assert!(
        LoadError::InvalidHeaderOrDigest
            .to_string()
            .starts_with("E608:")
    );
}
