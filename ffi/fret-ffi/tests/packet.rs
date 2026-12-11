use std::{collections::BTreeMap, ffi::CStr, mem, slice};

use fret_ffi::*;
use fret_render::{
    Affine2d, BlendMode, BorderWidths, ClipShape, Color, ColorMatrix, Corners, DrawCmd, DrawList,
    FontResolver, FontSource, GlyphKey, GlyphRunSource, Icon, IconPath, IconStyle, MaterialId,
    PositionedGlyph, QuadPaint, Rect, TextureId, UvRect, font_resolver,
};

const FONT: &[u8] = include_bytes!("../../../kits/fret-test/tests/fixtures/FiraMono-subset.ttf");

fn fonts() -> impl FontResolver {
    font_resolver(|id| {
        (id == 1).then_some(FontSource {
            data: FONT,
            index: 0,
            normalized_coords: &[],
            embolden: false,
            skew_degrees: None,
        })
    })
}

fn prepare(builder: &mut PacketBuilder, list: &DrawList) -> FretRenderPacket {
    builder
        .prepare(list, &fonts(), [160.0, 100.0], 1.25)
        .unwrap()
}

struct View<'a> {
    passes: &'a [FretPassDesc],
    transients: &'a [FretTransientDesc],
    commands: &'a [FretRenderCmd],
    atlas: &'a [FretAtlasOp],
    instances: &'a [FretGpuInstance],
    auxiliary: &'a [u32],
    staging: &'a [u8],
    material: &'a [u8],
}

/// # Safety
/// `packet` must be the builder's current frame. Hold its storage through all uses of the view.
unsafe fn view<'a>(packet: FretRenderPacket) -> View<'a> {
    fn pointer<T>(ptr: *const T, count: usize) -> *const T {
        if count == 0 {
            assert!(ptr.is_null());
            std::ptr::NonNull::<T>::dangling().as_ptr()
        } else {
            ptr
        }
    }
    macro_rules! read {
        ($ptr:expr, $count:expr) => {
            // SAFETY: All inputs are initialized spans in the current packet.
            unsafe { slice::from_raw_parts(pointer($ptr, $count), $count) }
        };
    }
    // SAFETY: The live packet owns all these byte spans.
    let (ssbo, staging, material) = unsafe {
        (
            packet.instance_ssbo.read().unwrap(),
            packet.atlas_staging.read().unwrap(),
            packet.material_payloads.read().unwrap(),
        )
    };
    let (instances, auxiliary) = ssbo.split_at(packet.auxiliary.start as usize);
    assert_eq!(instances.len() % FRET_INSTANCE_STRIDE as usize, 0);
    assert_eq!(auxiliary.len(), packet.auxiliary.count as usize);
    assert_eq!(auxiliary.len() % 16, 0);

    // SAFETY: The buffer is made of aligned, initialized words, and these POD views share them.
    let (instances, auxiliary) = unsafe {
        let (before, instances, after) = instances.align_to::<FretGpuInstance>();
        assert!(before.is_empty() && after.is_empty());
        let (before, auxiliary, after) = auxiliary.align_to::<u32>();
        assert!(before.is_empty() && after.is_empty());
        (instances, auxiliary)
    };
    View {
        passes: read!(packet.passes, packet.pass_count),
        transients: read!(packet.transients, packet.transient_count),
        commands: read!(packet.commands, packet.command_count),
        atlas: read!(packet.atlas_ops, packet.atlas_op_count),
        instances,
        auxiliary,
        staging,
        material,
    }
}

fn quad(list: &mut DrawList, bounds: Rect, color: Color) {
    list.push_quad(
        bounds,
        color,
        BorderWidths::default(),
        1.0,
        QuadPaint::default(),
    );
}

fn layer(list: &mut DrawList, bounds: Rect) {
    list.push(DrawCmd::PushLayer {
        opacity: 0.6,
        blend_mode: BlendMode::SrcOver,
        bounds,
        color_matrix: None,
    });
}

fn backdrop(list: &mut DrawList, bounds: Rect) {
    list.push(DrawCmd::BackdropBlur {
        bounds,
        corners: Corners::all(4.0),
        radius: 4.0,
        opacity: 0.75,
        saturation: 1.5,
    });
}

fn range<T>(slice: &[T], range: FretRange32) -> &[T] {
    &slice[range.start as usize..range.start as usize + range.count as usize]
}

fn certify_graph(view: &View<'_>) {
    let mut actual: BTreeMap<u32, (u32, u32, u32)> = BTreeMap::new();
    let mut command_count = 0;
    let mut instance_count = 0;
    for (index, pass) in view.passes.iter().enumerate() {
        let index = index as u32;
        let mut record = |resource: FretResourceRef, usage| {
            if resource.kind == FRET_RESOURCE_TRANSIENT {
                let life = actual.entry(resource.id).or_insert((index, index, 0));
                life.1 = index;
                life.2 |= usage;
            }
        };
        if pass.kind == FRET_PASS_COPY_RECT {
            assert_eq!(pass.commands.count, 0);
            assert_ne!(pass.target, pass.copy_source);
            record(pass.copy_source, FRET_USAGE_COPY_SRC);
            record(pass.target, FRET_USAGE_COPY_DST);
            let desc = view.transients[pass.target.id as usize];
            assert_eq!(pass.copy_extent, desc.extent);
            assert_eq!(pass.copy_source_origin, desc.origin);
        } else {
            assert_eq!(pass.kind, FRET_PASS_GRAPHICS);
            assert_eq!(pass.commands.start, command_count);
            command_count += pass.commands.count;
            record(pass.target, FRET_USAGE_ATTACHMENT);
            assert_eq!(pass.copy_source.kind, FRET_RESOURCE_NONE);
            for cmd in range(view.commands, pass.commands) {
                assert_ne!(cmd.source, pass.target);
                assert_ne!(cmd.secondary_source, pass.target);
                record(cmd.source, FRET_USAGE_SAMPLED);
                record(cmd.secondary_source, FRET_USAGE_SAMPLED);
                assert_eq!(cmd.instances.start, instance_count);
                instance_count += cmd.instances.count;
                for instance in range(view.instances, cmd.instances) {
                    for reference in &instance.refs[1..3] {
                        if *reference != FRET_NO_AUX {
                            assert!((*reference as usize) * 4 < view.auxiliary.len());
                        }
                    }
                }
            }
        }
    }
    assert_eq!(command_count as usize, view.commands.len());
    assert_eq!(instance_count as usize, view.instances.len());
    assert_eq!(actual.len(), view.transients.len());
    for (id, desc) in view.transients.iter().enumerate() {
        assert_eq!(
            actual[&(id as u32)],
            (desc.first_pass_idx, desc.last_pass_idx, desc.usage)
        );
        assert!(desc.extent.into_iter().all(|edge| edge > 0));
    }
}

#[test]
fn root_copy_layer_and_host_slot_keep_paint_order_with_exact_lifetimes() {
    let mut list = DrawList::new();
    quad(&mut list, Rect::new(1.0, 2.0, 20.0, 30.0), Color::WHITE);
    backdrop(&mut list, Rect::new(20.0, 10.0, 30.0, 40.0));
    let bounds = Rect::new(40.0, 10.0, 20.0, 10.0);
    let matrix = list.push_color_matrix(ColorMatrix::brightness(0.8));
    list.push(DrawCmd::PushLayer {
        opacity: 0.8,
        blend_mode: BlendMode::SrcOver,
        bounds,
        color_matrix: Some(matrix),
    });
    quad(&mut list, bounds, Color::WHITE);
    layer(&mut list, bounds);
    quad(&mut list, Rect::new(32.0, 6.0, 10.0, 4.0), Color::WHITE);
    list.push(DrawCmd::PopLayer);
    list.push(DrawCmd::PopLayer);
    quad(&mut list, bounds, Color::WHITE);
    list.push(DrawCmd::RenderSlot { id: 91, bounds });
    quad(&mut list, bounds, Color::WHITE);

    let mut builder = PacketBuilder::default();
    let packet = prepare(&mut builder, &list);
    assert_eq!(packet.target_extent, [200, 125]);
    // SAFETY: The builder is alive and holds the frame for this entire test.
    let view = unsafe { view(packet) };
    certify_graph(&view);
    assert_eq!(
        view.passes.iter().map(|pass| pass.kind).collect::<Vec<_>>(),
        [1, 2, 1, 1, 1, 1, 1, 1, 1]
    );
    assert_eq!(view.passes[2].load, FRET_CLEAR_TRANSPARENT);
    assert_eq!(view.passes[7].load, FRET_LOAD);
    assert_eq!(view.transients[0].first_pass_idx, 1);
    assert_eq!(view.transients[0].last_pass_idx, 4);
    assert_eq!(view.transients[3].first_pass_idx, 5);
    assert_eq!(view.transients[3].last_pass_idx, 8);
    assert!(view.transients[3].origin[0] < (bounds.x * packet.scale) as u32);

    let final_pass = view.passes.last().unwrap();
    let commands = range(view.commands, final_pass.commands);
    assert_eq!(final_pass.target.kind, FRET_RESOURCE_TARGET);
    assert_eq!(
        commands.iter().map(|cmd| cmd.kind).collect::<Vec<_>>(),
        [
            FRET_CMD_DRAW,
            FRET_CMD_DRAW,
            FRET_CMD_HOST_RENDER_SLOT,
            FRET_CMD_DRAW
        ]
    );
    assert_eq!(commands[2].id, 91);
    let composite = range(view.instances, commands[0].instances)[0];
    assert_eq!(composite.refs[0], FRET_INSTANCE_LAYER);
    assert_eq!(composite.color[3], 0.8);
    assert_eq!(
        view.auxiliary[composite.refs[2] as usize * 4],
        0.8_f32.to_bits()
    );
}

#[test]
fn real_glyphs_and_icons_share_a_guttered_dx12_shelf_and_replay_without_prior_uploads() {
    use skrifa::MetadataProvider;

    let face = skrifa::FontRef::from_index(FONT, 0).unwrap();
    let charmap = face.charmap();
    let glyph = |character, x| PositionedGlyph {
        key: GlyphKey {
            font_id: 1,
            glyph_id: charmap.map(character).unwrap().to_u32().try_into().unwrap(),
            size_px_q4: 20 * 16,
        },
        x,
        y: 21.0,
    };
    let icon = Icon::new(vec![IconPath::new(
        "M 4 4 H 20 V 20 H 4 Z",
        IconStyle::Fill,
    )]);
    let mut list = DrawList::new();
    list.push_glyph_run(
        &[
            glyph('B', -500.0),
            glyph('A', 5.0),
            glyph('B', 24.0),
            glyph('A', 45.0),
        ],
        Color::WHITE,
    );
    list.push_icon(&icon, Rect::new(65.0, 10.0, 17.0, 17.0), Color::BLACK);
    let GlyphRunSource::Text { start, count } =
        list.append_glyphs_at(&[glyph('A', 87.0)], [0.0; 2])
    else {
        unreachable!()
    };
    list.push_glyph_pass(
        GlyphRunSource::PrivateText { start, count },
        Color::WHITE,
        [0.0; 2],
        0.0,
    );
    let mut builder = PacketBuilder::default();

    let packet = prepare(&mut builder, &list);
    // SAFETY: The view is used before modifying the builder again.
    let first = unsafe { view(packet) };
    certify_graph(&first);
    assert_eq!(first.atlas.len(), 2);
    assert_eq!(first.atlas[0].flags, 0);
    assert_eq!(first.atlas[1].flags, FRET_ATLAS_PRIVATE);
    assert_eq!(first.commands[0].instances.count, 4);
    assert_eq!(first.instances[0].uv, first.instances[2].uv);
    let public = &first.atlas[0];
    assert_eq!(first.instances[0].uv[0] * public.page_extent[0] as f32, 1.0);
    assert_ne!(first.commands[0].source, first.commands[1].source);
    for op in first.atlas {
        assert_eq!(op.format, FRET_FORMAT_R8_UNORM);
        assert_eq!(op.row_pitch % 256, 0);
        assert_eq!(op.staging.start % 512, 0);
        assert_eq!(op.staging.count, op.row_pitch * op.extent[1]);
        let rows = range(first.staging, op.staging);
        assert!(rows[..op.row_pitch as usize].iter().all(|&byte| byte == 0));
        for row in rows.chunks_exact(op.row_pitch as usize) {
            assert!(row[op.extent[0] as usize..].iter().all(|&byte| byte == 0));
        }
    }
    for index in [0, 1, 3] {
        let uv = first.instances[index].uv;
        let [x, y, x2, y2] = uv.map(|v| (v * public.page_extent[0] as f32) as usize);
        let pitch = public.row_pitch as usize;
        assert!(x >= 1 && y >= 1 && x < x2 && y < y2);
        assert!((y..y2).any(|row| {
            first.staging[row * pitch + x..row * pitch + x2]
                .iter()
                .any(|&value| value > 0)
        }));
        assert!(
            (y..y2).all(|row| first.staging[row * pitch + x - 1] == 0
                && first.staging[row * pitch + x2] == 0)
        );
    }
    let (expected_ops, expected_staging) = (first.atlas.to_vec(), first.staging.to_vec());

    let packet = prepare(&mut builder, &list);
    // SAFETY: This is the newly produced packet.
    let second = unsafe { view(packet) };
    assert_eq!(second.atlas, &expected_ops);
    assert_eq!(second.staging, &expected_staging);
}

#[test]
fn packet_keeps_texture_material_and_clip_metadata_in_bounded_ranges() {
    let mut list = DrawList::new();
    let bounds = Rect::new(2.0, 3.0, 20.0, 20.0);
    list.push(DrawCmd::PushClip(ClipShape::new(bounds, Corners::all(4.0))));
    list.push_transform(Affine2d::translation([5.0, 2.0]).matrix());
    list.push_external_texture(
        bounds,
        TextureId(0),
        UvRect::FULL,
        Color::WHITE,
        Corners::all(2.0),
    );
    list.push_material(bounds, MaterialId(12), &[11, 33, 99], 0.4, 18);
    list.push(DrawCmd::PopTransform);
    list.push(DrawCmd::PopClip);

    let mut builder = PacketBuilder::default();
    let packet = prepare(&mut builder, &list);
    // SAFETY: `builder` owns the frame until after the last access.
    let view = unsafe { view(packet) };
    certify_graph(&view);
    assert_eq!(
        view.commands[0].source,
        FretResourceRef {
            kind: FRET_RESOURCE_EXTERNAL_TEXTURE,
            id: 0
        }
    );
    let material = view.commands[1];
    assert_eq!(material.kind, FRET_CMD_CUSTOM_MATERIAL);
    assert_eq!(material.id, 12);
    assert_eq!(material.vertex_count, 18);
    assert_eq!(range(view.material, material.payload), [11, 33, 99]);
    assert_eq!(view.instances[1].params[0], 0.4);
    assert_eq!(view.instances[1].transform_x, [1.0, 0.0, 5.0, 0.0]);
    assert_eq!(view.instances[0].refs[1], view.instances[1].refs[1]);
    assert_eq!(view.auxiliary[16], FRET_NO_AUX);
}

#[test]
fn rejected_frame_does_not_pollute_the_next_preparation() {
    let mut list = DrawList::new();
    let mut builder = PacketBuilder::default();
    let bounds = Rect::new(1.0, 1.0, 8.0, 8.0);
    layer(&mut list, bounds);
    list.push(DrawCmd::RenderSlot { id: 9, bounds });
    list.push(DrawCmd::PopLayer);
    assert_eq!(
        builder
            .prepare(&list, &fonts(), [10.0; 2], 1.0)
            .unwrap_err(),
        FRET_ERR_UNSUPPORTED
    );

    list.clear();
    list.push(DrawCmd::PushClip(ClipShape::rect(bounds)));
    layer(&mut list, bounds);
    list.push(DrawCmd::PopClip);
    list.push(DrawCmd::PopLayer);
    assert_eq!(
        builder
            .prepare(&list, &fonts(), [10.0; 2], 1.0)
            .unwrap_err(),
        FRET_ERR_INVALID_ARGUMENT
    );

    list.clear();
    list.push(DrawCmd::RenderSlot { id: 9, bounds });
    backdrop(&mut list, bounds);
    assert_eq!(
        builder
            .prepare(&list, &fonts(), [10.0; 2], 1.0)
            .unwrap_err(),
        FRET_ERR_UNSUPPORTED
    );

    list.clear();
    let packet = prepare(&mut builder, &list);
    // SAFETY: Even an empty view belongs to the latest successful output.
    let view = unsafe { view(packet) };
    assert!(view.passes.is_empty() && view.transients.is_empty() && view.atlas.is_empty());
    assert!(view.instances.is_empty() && view.auxiliary.is_empty() && view.material.is_empty());
}

#[test]
fn unchanged_warmed_geometry_uses_no_new_allocations() {
    let mut list = DrawList::new();
    let bounds = Rect::new(2.0, 4.0, 50.0, 50.0);
    list.push(DrawCmd::PushClip(ClipShape::new(bounds, Corners::all(4.0))));
    layer(&mut list, bounds);
    quad(&mut list, bounds, Color::WHITE);
    list.push(DrawCmd::PopLayer);
    list.push(DrawCmd::PopClip);
    let mut builder = PacketBuilder::default();
    prepare(&mut builder, &list);
    assert_eq!(
        allocation_counter::measure(|| {
            for _ in 0..20 {
                std::hint::black_box(prepare(&mut builder, &list));
            }
        })
        .count_total,
        0
    );
}

#[test]
fn module_query_returns_generated_entry_names_and_aligned_vulkan_words() {
    for format in [FRET_SHADER_HLSL, FRET_SHADER_SPIRV, FRET_SHADER_MSL] {
        let module = fret_render_shader_module(format);
        // SAFETY: The shader query returns immutable process-lifetime bytes and C strings.
        let (code, vs, fs) = unsafe {
            (
                module.code.read().unwrap(),
                CStr::from_ptr(module.vertex_entry.data.cast()),
                CStr::from_ptr(module.fragment_entry.data.cast()),
            )
        };
        assert_eq!(vs.to_bytes().len(), module.vertex_entry.len);
        assert_eq!(fs.to_bytes().len(), module.fragment_entry.len);
        assert_ne!(vs, fs);
        if format == FRET_SHADER_SPIRV {
            assert!(module.code.data.cast::<u32>().is_aligned());
            assert_eq!(code[..4], 0x0723_0203_u32.to_le_bytes());
            let words: Vec<_> = code
                .as_chunks::<4>()
                .0
                .iter()
                .map(|word| u32::from_le_bytes(*word))
                .collect();
            let mut entries = Vec::new();
            let mut i = 5;
            while i < words.len() {
                let count = (words[i] >> 16) as usize;
                assert!(count > 0);
                if words[i] & 0xffff == 15 {
                    let name = words[i + 3..i + count]
                        .iter()
                        .flat_map(|word| word.to_le_bytes())
                        .take_while(|&byte| byte != 0)
                        .collect::<Vec<_>>();
                    entries.push((words[i + 1], name));
                }
                i += count;
            }
            assert!(entries.contains(&(0, vs.to_bytes().to_vec())));
            assert!(entries.contains(&(4, fs.to_bytes().to_vec())));
        } else {
            let code = std::str::from_utf8(code).unwrap();
            assert!(code.contains(vs.to_str().unwrap()) && code.contains(fs.to_str().unwrap()));
        }
    }
    assert_eq!(fret_render_shader_module(0).code.len, 0);
}

#[test]
fn pod_layout_matches_c99_render_header() {
    assert_eq!(mem::size_of::<FretRange32>(), 8);
    assert_eq!(mem::size_of::<FretAtlasOp>(), 48);
    assert_eq!(mem::size_of::<FretTransientDesc>(), 32);
    assert_eq!(mem::size_of::<FretPassDesc>(), 56);
    assert_eq!(mem::size_of::<FretRenderCmd>(), 64);
    assert_eq!(mem::size_of::<FretGpuInstance>(), 128);
    assert_eq!(mem::offset_of!(FretGpuInstance, refs), 112);
    assert_eq!(mem::size_of::<FretShaderGlobals>(), 32);
    assert_eq!(mem::offset_of!(FretShaderGlobals, auxiliary_base_word), 24);
    assert_eq!(
        mem::offset_of!(FretRenderPacket, auxiliary),
        14 * mem::size_of::<usize>()
    );
    assert_eq!(
        mem::size_of::<FretRenderPacket>(),
        14 * mem::size_of::<usize>() + 24
    );
}
