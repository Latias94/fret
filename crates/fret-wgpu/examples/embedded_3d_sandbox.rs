//! Run with `cargo run -p fret-wgpu --example embedded_3d_sandbox`.
//! Pass `--headless` to verify scene composition and world-space picking offscreen.

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::{sync::Arc, time::Instant};

    use fret_core::layout::{EdgeInsets, Length, Position, Size, ViewportMetrics, layout_tree};
    use fret_core::paint::extract_draw_list;
    use fret_core::text::{Blob, GenericFamily, TextLayoutCache, TextStyle};
    use fret_core::{
        ActionId, InputEvent, NodeId, NodeKind, NodeStyle, PointerButton, PointerId, Ray3,
        UiAction, UiTree, WorldUiQuad, ray_plane_to_ui_point,
    };
    use fret_render::{Color, Corners, DrawList, TextureId, UiSurface};
    use fret_wgpu::atlas::FontSource;
    use fret_wgpu::{
        AlphaMode, ColorTransfer, ExternalTextureDesc, FrameStats, PassTargetKey, UiPassState,
        WgpuUiRenderer, ortho_projection,
    };
    use glam::{Mat4, Vec3, camera::rh::proj::directx::perspective, vec3};
    use winit::application::ApplicationHandler;
    use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
    use winit::event::{ElementState, MouseButton, WindowEvent};
    use winit::event_loop::{ActiveEventLoop, EventLoop};
    use winit::window::{Window, WindowId};

    const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
    const SCENE_SIZE: [u32; 2] = [320, 200];
    const VIEWPORT: TextureId = TextureId(1);
    const TOGGLE: ActionId = ActionId(1);
    const PANEL_SIZE: [f32; 2] = [250.0, 135.0];
    const PIXELS_PER_UNIT: f32 = 145.0;
    const ACCENT: Color = Color::from_linear(0.12, 0.80, 0.67, 1.0);
    const SURFACE: Color = Color::from_linear(0.026, 0.044, 0.078, 1.0);
    const TITLE: Color = Color::from_linear(0.92, 0.96, 1.0, 1.0);
    const LABEL: Color = Color::from_linear(0.59, 0.72, 0.83, 1.0);
    const BACKGROUND: wgpu::Color = wgpu::Color {
        r: 0.011,
        g: 0.018,
        b: 0.037,
        a: 1.0,
    };

    struct Layer {
        tree: UiTree,
        root: NodeId,
        text: TextLayoutCache,
        list: DrawList,
        pass: UiPassState,
        font_namespace: u32,
    }

    impl Layer {
        fn new(renderer: &WgpuUiRenderer, tree: UiTree, root: NodeId, font_namespace: u32) -> Self {
            let mut text = TextLayoutCache::new();
            let fonts = text.font_collection_mut();
            let families = fonts.register_fonts(Blob::new(Arc::new(ttf_noto_sans::REGULAR)), None);
            fonts.set_generic_families(
                GenericFamily::SansSerif,
                families.into_iter().map(|(id, _)| id),
            );
            Self {
                tree,
                root,
                text,
                list: DrawList::new(),
                pass: renderer.create_pass_state(),
                font_namespace,
            }
        }

        fn prepare(
            &mut self,
            renderer: &mut WgpuUiRenderer,
            queue: &wgpu::Queue,
            target: PassTargetKey,
            surface: UiSurface,
        ) -> FrameStats {
            // Every text box in the sandbox has explicit dimensions.
            layout_tree(
                &mut self.tree,
                ViewportMetrics::new(surface.logical_size()),
                |_, _, _, _, _| Size::ZERO,
            );
            extract_draw_list(
                &self.tree,
                self.root,
                &mut self.text,
                surface.scale_factor(),
                &mut self.list,
            );
            self.tree.clear_dirty();
            // Each layer has a separate text cache with its own local font IDs.
            for glyph in &mut self.list.glyphs {
                glyph.key.font_id = 2 * glyph.key.font_id + self.font_namespace;
            }
            renderer
                .prepare_with_fonts(&mut self.pass, queue, &self.list, target, surface, |id| {
                    self.text.font(id / 2).map(|font| FontSource {
                        data: font.face.data.data(),
                        index: font.face.index,
                        normalized_coords: &font.normalized_coords,
                        embolden: font.synthesis.embolden(),
                        skew_degrees: font.synthesis.skew(),
                    })
                })
                .expect("prepare UI layer")
        }
    }

    fn fixed(width: f32, height: f32, left: f32, top: f32) -> NodeStyle {
        NodeStyle {
            width: Length::Px(width),
            height: Length::Px(height),
            position: Position::Absolute,
            inset: EdgeInsets {
                left: Some(Length::Px(left)),
                top: Length::Px(top),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn child(tree: &mut UiTree, parent: NodeId, kind: NodeKind, style: NodeStyle) -> NodeId {
        let id = tree.spawn(kind, style);
        tree.append_child(parent, id).unwrap();
        id
    }

    fn label(
        tree: &mut UiTree,
        parent: NodeId,
        text: &str,
        mut style: NodeStyle,
        size: f32,
        color: Color,
    ) -> NodeId {
        style.text_color = color;
        let id = child(tree, parent, NodeKind::Text(text.into()), style);
        tree.set_text_style(
            id,
            TextStyle {
                font_size: Length::Px(size),
                wrap: false,
                ..Default::default()
            },
        )
        .unwrap();
        id
    }

    fn overlay(renderer: &WgpuUiRenderer) -> Layer {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, fixed(960.0, 600.0, 0.0, 0.0));
        let card = child(
            &mut tree,
            root,
            NodeKind::Box,
            NodeStyle {
                background: SURFACE,
                corners: Corners::all(16.0),
                shadow_blur: 12.0,
                ..fixed(338.0, 112.0, 24.0, 24.0)
            },
        );
        label(
            &mut tree,
            card,
            "Embedded 3D sandbox",
            fixed(300.0, 38.0, 19.0, 13.0),
            24.0,
            TITLE,
        );
        label(
            &mut tree,
            card,
            "Click the panel to pause the cube.",
            fixed(300.0, 30.0, 19.0, 62.0),
            16.0,
            LABEL,
        );
        let viewport = child(
            &mut tree,
            root,
            NodeKind::Box,
            NodeStyle {
                width: Length::Px(344.0),
                height: Length::Px(248.0),
                position: Position::Absolute,
                inset: EdgeInsets {
                    right: Some(Length::Px(24.0)),
                    bottom: Length::Px(24.0),
                    ..Default::default()
                },
                background: SURFACE,
                corners: Corners::all(12.0),
                shadow_blur: 10.0,
                ..Default::default()
            },
        );
        label(
            &mut tree,
            viewport,
            "Scene viewport",
            fixed(300.0, 28.0, 13.0, 7.0),
            16.0,
            LABEL,
        );
        child(
            &mut tree,
            viewport,
            NodeKind::Viewport {
                texture: VIEWPORT,
                uv: fret_render::UvRect::FULL,
                interactive: false,
            },
            fixed(320.0, 200.0, 12.0, 36.0),
        );
        Layer::new(renderer, tree, root, 0)
    }

    fn panel(renderer: &WgpuUiRenderer) -> (Layer, NodeId) {
        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            NodeStyle {
                background: SURFACE,
                border_color: ACCENT,
                border_width: 1.0,
                corners: Corners::all(12.0),
                ..fixed(PANEL_SIZE[0], PANEL_SIZE[1], 0.0, 0.0)
            },
        );
        label(
            &mut tree,
            root,
            "World space",
            fixed(210.0, 30.0, 18.0, 15.0),
            23.0,
            TITLE,
        );
        let button = label(
            &mut tree,
            root,
            "Pause rotation",
            NodeStyle {
                background: ACCENT,
                corners: Corners::all(6.0),
                padding: EdgeInsets::all(Length::Px(11.0)),
                focusable: true,
                ..fixed(214.0, 48.0, 18.0, 68.0)
            },
            17.0,
            SURFACE,
        );
        tree.set_click_action(button, TOGGLE);
        (Layer::new(renderer, tree, root, 1), button)
    }

    fn texture(
        device: &wgpu::Device,
        [width, height]: [u32; 2],
        format: wgpu::TextureFormat,
        usage: wgpu::TextureUsages,
    ) -> wgpu::Texture {
        device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
        })
    }

    fn depth_view(device: &wgpu::Device, size: [u32; 2]) -> wgpu::TextureView {
        texture(device, size, DEPTH, wgpu::TextureUsages::RENDER_ATTACHMENT)
            .create_view(&Default::default())
    }

    fn camera([width, height]: [u32; 2]) -> Mat4 {
        perspective(48_f32.to_radians(), width as f32 / height as f32, 0.1, 50.0)
    }

    struct Cube {
        pipeline: wgpu::RenderPipeline,
        uniforms: [(wgpu::Buffer, wgpu::BindGroup); 2],
    }

    impl Cube {
        fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
            let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("Sandbox cube"),
                source: wgpu::ShaderSource::Wgsl(CUBE_SHADER.into()),
            });
            let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("Sandbox cube"),
                layout: None,
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some("fs"),
                    compilation_options: Default::default(),
                    targets: &[Some(format.into())],
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH,
                    depth_write_enabled: Some(true),
                    depth_compare: Some(wgpu::CompareFunction::Less),
                    stencil: Default::default(),
                    bias: Default::default(),
                }),
                multisample: Default::default(),
                multiview_mask: None,
                cache: None,
            });
            let layout = pipeline.get_bind_group_layout(0);
            let uniforms = std::array::from_fn(|_| {
                let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                    label: None,
                    size: 64,
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                let binding = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: None,
                    layout: &layout,
                    entries: &[wgpu::BindGroupEntry {
                        binding: 0,
                        resource: buffer.as_entire_binding(),
                    }],
                });
                (buffer, binding)
            });
            Self { pipeline, uniforms }
        }

        fn update(
            &self,
            queue: &wgpu::Queue,
            index: usize,
            projection: Mat4,
            position: Vec3,
            angle: f32,
        ) {
            let model = Mat4::from_translation(position)
                * Mat4::from_rotation_y(angle)
                * Mat4::from_rotation_x(angle * 0.5 + 0.35);
            queue.write_buffer(
                &self.uniforms[index].0,
                0,
                bytemuck::bytes_of(&(projection * model).to_cols_array()),
            );
        }

        fn render(&self, pass: &mut wgpu::RenderPass<'_>, index: usize) {
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.uniforms[index].1, &[]);
            pass.draw(0..36, 0..1);
        }
    }

    struct Sandbox {
        device: wgpu::Device,
        queue: wgpu::Queue,
        renderer: WgpuUiRenderer,
        format: wgpu::TextureFormat,
        overlay: Layer,
        panel: Layer,
        button: NodeId,
        cube: Cube,
        scene_view: wgpu::TextureView,
        scene_depth: wgpu::TextureView,
        depth: wgpu::TextureView,
        size: [u32; 2],
        scale: f32,
        model: Mat4,
        angle: f32,
        paused: bool,
    }

    impl Sandbox {
        fn new(
            device: wgpu::Device,
            queue: wgpu::Queue,
            format: wgpu::TextureFormat,
            size: [u32; 2],
            scale: f32,
        ) -> Self {
            let scene_view = texture(
                &device,
                SCENE_SIZE,
                format,
                wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            )
            .create_view(&Default::default());
            let mut renderer = WgpuUiRenderer::new(&device);
            renderer.register_external_texture(
                VIEWPORT,
                ExternalTextureDesc {
                    view: scene_view.clone(),
                    transfer: ColorTransfer::Linear,
                    alpha: AlphaMode::Straight,
                    filter: wgpu::FilterMode::Linear,
                    owner: None,
                },
            );
            let overlay = overlay(&renderer);
            let (panel, button) = panel(&renderer);
            let mut sandbox = Self {
                scene_depth: depth_view(&device, SCENE_SIZE),
                depth: depth_view(&device, size),
                cube: Cube::new(&device, format),
                device,
                queue,
                renderer,
                format,
                overlay,
                panel,
                button,
                scene_view,
                size,
                scale,
                model: Mat4::from_translation(vec3(1.05, 0.30, -3.75))
                    * Mat4::from_rotation_y(-0.18),
                angle: 0.0,
                paused: false,
            };
            sandbox.resize(size, scale);
            sandbox
        }

        fn resize(&mut self, size: [u32; 2], scale: f32) {
            if self.size != size {
                self.depth = depth_view(&self.device, size);
                self.size = size;
            }
            self.scale = scale;
            let [width, height] = self.logical_size();
            let style = self.overlay.tree.style_mut(self.overlay.root).unwrap();
            style.width = Length::Px(width);
            style.height = Length::Px(height);
        }

        fn logical_size(&self) -> [f32; 2] {
            self.size.map(|n| n as f32 / self.scale)
        }

        fn click(&mut self, x: f32, y: f32) -> bool {
            let [width, height] = self.size.map(|n| n as f32);
            let ndc = vec3(2.0 * x / width - 1.0, 1.0 - 2.0 * y / height, 1.0);
            let ray = Ray3 {
                origin: [0.0; 3],
                dir: camera(self.size)
                    .inverse()
                    .project_point3(ndc)
                    .normalize()
                    .to_array(),
            };
            let quad = WorldUiQuad {
                origin: self.model.transform_point3(Vec3::ZERO).to_array(),
                right: self.model.transform_vector3(Vec3::X).to_array(),
                down: self.model.transform_vector3(Vec3::NEG_Y).to_array(),
                width_px: PANEL_SIZE[0],
                height_px: PANEL_SIZE[1],
                pixels_per_unit: PIXELS_PER_UNIT,
            };
            let Some(hit) = ray_plane_to_ui_point(ray, quad).filter(|hit| hit.front_facing) else {
                return false;
            };
            let id = PointerId::Ray(0);
            let button = PointerButton::Primary;
            self.panel.tree.dispatch_input(
                self.panel.root,
                InputEvent::PointerDown {
                    id,
                    x: hit.x,
                    y: hit.y,
                    button,
                },
            );
            self.panel.tree.dispatch_input(
                self.panel.root,
                InputEvent::PointerUp {
                    id,
                    x: hit.x,
                    y: hit.y,
                    button,
                },
            );
            let triggered = self
                .panel
                .tree
                .drain_actions()
                .any(|action| matches!(action, UiAction::Trigger { action: TOGGLE, .. }));
            if triggered {
                self.paused = !self.paused;
                let text = if self.paused {
                    "Resume rotation"
                } else {
                    "Pause rotation"
                };
                self.panel.tree.set_text(self.button, text).unwrap();
                let color = if self.paused {
                    Color::from_linear(0.95, 0.53, 0.24, 1.0)
                } else {
                    ACCENT
                };
                self.panel.tree.set_background(self.button, color).unwrap();
            }
            triggered
        }

        fn draw(&mut self, output: &wgpu::TextureView, dt: f32) -> [FrameStats; 2] {
            if !self.paused {
                self.angle += dt;
            }
            let projection = camera(self.size);
            let [width, height] = self.logical_size();
            let screen = UiSurface::ScreenOverlay {
                width,
                height,
                scale_factor: self.scale,
            };
            let world = UiSurface::WorldSpace3D {
                width: PANEL_SIZE[0],
                height: PANEL_SIZE[1],
                pixels_per_unit: PIXELS_PER_UNIT,
                model_matrix: self.model.to_cols_array_2d(),
            };
            let target = PassTargetKey {
                color_format: self.format,
                depth_format: None,
                sample_count: 1,
            };
            let overlay = self
                .overlay
                .prepare(&mut self.renderer, &self.queue, target, screen);
            let panel = self.panel.prepare(
                &mut self.renderer,
                &self.queue,
                PassTargetKey {
                    depth_format: Some(DEPTH),
                    ..target
                },
                world,
            );
            self.cube.update(
                &self.queue,
                0,
                camera(SCENE_SIZE),
                vec3(0.0, 0.0, -4.6),
                self.angle,
            );
            self.cube.update(
                &self.queue,
                1,
                projection,
                vec3(-1.30, -0.25, -5.10),
                self.angle,
            );

            let mut encoder = self.device.create_command_encoder(&Default::default());
            {
                let mut pass = render_pass(
                    &mut encoder,
                    &self.scene_view,
                    Some(&self.scene_depth),
                    wgpu::LoadOp::Clear(BACKGROUND),
                );
                self.cube.render(&mut pass, 0);
            }
            {
                let mut pass = render_pass(
                    &mut encoder,
                    output,
                    Some(&self.depth),
                    wgpu::LoadOp::Clear(BACKGROUND),
                );
                self.cube.render(&mut pass, 1);
                self.renderer
                    .render(&self.panel.pass, &mut pass, projection.to_cols_array_2d());
            }
            {
                let mut pass = render_pass(&mut encoder, output, None, wgpu::LoadOp::Load);
                self.renderer.render(
                    &self.overlay.pass,
                    &mut pass,
                    ortho_projection(width, height),
                );
            }
            self.queue.submit([encoder.finish()]);
            [overlay, panel]
        }
    }

    fn render_pass<'a>(
        encoder: &'a mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        depth: Option<&wgpu::TextureView>,
        load: wgpu::LoadOp<wgpu::Color>,
    ) -> wgpu::RenderPass<'a> {
        encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: depth.map(|view| wgpu::RenderPassDepthStencilAttachment {
                view,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(1.0),
                    store: wgpu::StoreOp::Discard,
                }),
                stencil_ops: None,
            }),
            ..Default::default()
        })
    }

    struct Windowed {
        window: Arc<Window>,
        surface: wgpu::Surface<'static>,
        config: wgpu::SurfaceConfiguration,
        sandbox: Sandbox,
        cursor: PhysicalPosition<f64>,
        clock: Instant,
    }

    #[derive(Default)]
    struct App(Option<Windowed>);

    impl ApplicationHandler for App {
        fn resumed(&mut self, event_loop: &ActiveEventLoop) {
            if self.0.is_some() {
                return;
            }
            let window = Arc::new(
                event_loop
                    .create_window(
                        Window::default_attributes()
                            .with_title("Fret · Embedded 3D sandbox")
                            .with_inner_size(LogicalSize::new(960.0, 600.0))
                            .with_min_inner_size(LogicalSize::new(640.0, 460.0)),
                    )
                    .expect("sandbox window"),
            );
            let instance = wgpu::Instance::default();
            let surface = instance
                .create_surface(window.clone())
                .expect("sandbox surface");
            let (adapter, device, queue) = gpu(&instance, Some(&surface));
            let PhysicalSize { width, height } = window.inner_size();
            let config = surface
                .get_default_config(&adapter, width, height)
                .expect("surface configuration");
            surface.configure(&device, &config);
            let sandbox = Sandbox::new(
                device,
                queue,
                config.format,
                [width, height],
                window.scale_factor() as f32,
            );
            window.request_redraw();
            self.0 = Some(Windowed {
                window,
                surface,
                config,
                sandbox,
                cursor: PhysicalPosition::default(),
                clock: Instant::now(),
            });
        }

        fn window_event(
            &mut self,
            event_loop: &ActiveEventLoop,
            _id: WindowId,
            event: WindowEvent,
        ) {
            let Some(state) = &mut self.0 else { return };
            match event {
                WindowEvent::CloseRequested => event_loop.exit(),
                WindowEvent::Resized(size) => state.resize(size),
                WindowEvent::ScaleFactorChanged { .. } => state.resize(state.window.inner_size()),
                WindowEvent::CursorMoved { position, .. } => state.cursor = position,
                WindowEvent::MouseInput {
                    state: ElementState::Pressed,
                    button: MouseButton::Left,
                    ..
                } => {
                    state
                        .sandbox
                        .click(state.cursor.x as f32, state.cursor.y as f32);
                }
                WindowEvent::RedrawRequested => {
                    state.redraw();
                    state.window.request_redraw();
                }
                _ => {}
            }
        }
    }

    impl Windowed {
        fn resize(&mut self, size: PhysicalSize<u32>) {
            if size.width == 0 || size.height == 0 {
                return;
            }
            self.config.width = size.width;
            self.config.height = size.height;
            self.surface.configure(&self.sandbox.device, &self.config);
            self.sandbox
                .resize([size.width, size.height], self.window.scale_factor() as f32);
        }

        fn redraw(&mut self) {
            let frame = match self.surface.get_current_texture() {
                wgpu::CurrentSurfaceTexture::Success(frame)
                | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => frame,
                wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                    self.resize(self.window.inner_size());
                    return;
                }
                wgpu::CurrentSurfaceTexture::Validation => panic!("invalid sandbox surface"),
                _ => return,
            };
            let now = Instant::now();
            let dt = now.duration_since(self.clock).as_secs_f32().min(0.1);
            self.clock = now;
            let view = frame.texture.create_view(&Default::default());
            self.sandbox.draw(&view, dt);
            self.sandbox.queue.present(frame);
        }
    }

    fn gpu(
        instance: &wgpu::Instance,
        surface: Option<&wgpu::Surface<'_>>,
    ) -> (wgpu::Adapter, wgpu::Device, wgpu::Queue) {
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: surface,
            ..Default::default()
        }))
        .expect("sandbox GPU adapter");
        let (device, queue) = pollster::block_on(adapter.request_device(&Default::default()))
            .expect("sandbox GPU device");
        (adapter, device, queue)
    }

    fn capture(sandbox: &Sandbox, target: &wgpu::Texture) -> Vec<[u8; 4]> {
        let row = target.width() * 4;
        let buffer = sandbox.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(row * target.height()),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = sandbox.device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row),
                    rows_per_image: None,
                },
            },
            target.size(),
        );
        let submission = sandbox.queue.submit([encoder.finish()]);
        let (send, recv) = std::sync::mpsc::sync_channel(1);
        buffer.map_async(wgpu::MapMode::Read, .., move |r| send.send(r).unwrap());
        sandbox
            .device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: None,
            })
            .unwrap();
        recv.recv().unwrap().unwrap();
        bytemuck::cast_slice(&buffer.get_mapped_range(..).unwrap()).to_vec()
    }

    fn headless() {
        let (adapter, device, queue) = gpu(&wgpu::Instance::default(), None);
        let size = [960, 600];
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let target = texture(
            &device,
            size,
            format,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        );
        let view = target.create_view(&Default::default());
        let mut sandbox = Sandbox::new(device, queue, format, size, 1.0);
        let [hud, world] = sandbox.draw(&view, 0.0);
        assert_eq!(hud.external_textures, 1);
        assert!(hud.glyph_instances > 20 && world.glyph_instances > 12);
        let before = capture(&sandbox, &target);
        assert_ne!(
            before[(118 * size[0] + 44) as usize],
            before[0],
            "screen HUD card"
        );
        sandbox.draw(&view, 0.8);
        let rotating = capture(&sandbox, &target);
        let [width, height] = size.map(|n| n as f32);
        let viewport_changed = (364..564).any(|y| {
            (604..924).any(|x| {
                let i = (y * size[0] + x) as usize;
                before[i] != rotating[i]
            })
        });
        assert!(
            viewport_changed,
            "rotating cube changed the embedded viewport pixels"
        );
        let local = vec3(0.3, (PANEL_SIZE[1] * 0.5 - 95.0) / PIXELS_PER_UNIT, 0.0);
        let ndc = camera(size).project_point3(sandbox.model.transform_point3(local));
        let (x, y) = ((ndc.x + 1.0) * width * 0.5, (1.0 - ndc.y) * height * 0.5);
        let pixel = (y as u32 * size[0] + x as u32) as usize;
        assert!(
            rotating[pixel][1] > rotating[pixel][0],
            "world button is green before the click"
        );
        assert!(!sandbox.click(0.0, 0.0));
        assert!(sandbox.click(x, y));
        sandbox.draw(&view, 1.0);
        let paused = capture(&sandbox, &target);
        assert_eq!(sandbox.angle, 0.8);
        assert!(
            paused[pixel][0] > paused[pixel][1],
            "world button changed color after the click"
        );
        assert!(sandbox.click(x, y));
        println!(
            "{}: screen HUD, live texture viewport, and world-space click verified",
            adapter.get_info().name
        );
    }

    pub fn run() {
        if std::env::args().any(|arg| arg == "--headless") {
            headless();
        } else {
            EventLoop::new()
                .expect("sandbox event loop")
                .run_app(&mut App::default())
                .expect("run sandbox");
        }
    }

    const CUBE_SHADER: &str = r"
@group(0) @binding(0) var<uniform> mvp: mat4x4<f32>;
const POINTS: array<vec3<f32>, 8> = array(
    vec3<f32>(-1,-1,-1), vec3<f32>(1,-1,-1), vec3<f32>(1,1,-1), vec3<f32>(-1,1,-1),
    vec3<f32>(-1,-1,1), vec3<f32>(1,-1,1), vec3<f32>(1,1,1), vec3<f32>(-1,1,1));
const TRIANGLES: array<u32, 36> = array(
    0u,2u,1u,0u,3u,2u, 4u,5u,6u,4u,6u,7u, 0u,4u,7u,0u,7u,3u,
    1u,2u,6u,1u,6u,5u, 3u,7u,6u,3u,6u,2u, 0u,1u,5u,0u,5u,4u);
const PALETTE: array<vec3<f32>, 6> = array(
    vec3<f32>(0.05,0.18,0.36), vec3<f32>(0.11,0.50,0.98), vec3<f32>(0.08,0.72,0.66),
    vec3<f32>(0.05,0.33,0.58), vec3<f32>(0.50,0.80,1), vec3<f32>(0.08,0.12,0.30));
struct Vertex {
    @builtin(position) position: vec4<f32>,
    @location(0) color: vec3<f32>,
}
@vertex fn vs(@builtin(vertex_index) i: u32) -> Vertex {
    let position = POINTS[TRIANGLES[i]];
    let color = PALETTE[i / 6u] * (0.8 + 0.2 * (position.y * 0.5 + 0.5));
    return Vertex(mvp * vec4<f32>(position * 0.72, 1), color);
}
@fragment fn fs(input: Vertex) -> @location(0) vec4<f32> { return vec4<f32>(input.color, 1); }
";
}

fn main() {
    #[cfg(not(target_arch = "wasm32"))]
    native::run();
}
