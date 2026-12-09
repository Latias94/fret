use std::collections::BTreeSet;

use fret_base::{ScrollAlign, ScrollAnchor, SizeModel, VirtualAxis};
use fret_core::value::VectorChannel;
use fret_data::UiValue;
use fret_inspector::{Consensus, FieldView, GroupId, InspectorController, TargetId};
use fret_render::{Color, DrawList, Rect, UiSurface, UvRect};
use fret_wgpu::{PassTargetKey, UiPassState, UiRenderPass, WgpuUiRenderer};
use serde::Serialize;
use wasm_bindgen::prelude::*;
use web_sys::HtmlCanvasElement;

#[path = "docking.rs"]
mod docking;
#[allow(dead_code)]
#[path = "../../../../crates/fret-host/examples/editor/model.rs"]
mod model;
#[allow(dead_code)]
mod scene {
    include!(concat!(env!("OUT_DIR"), "/studio_scene.rs"));
}
#[path = "../gpu_canvas.rs"]
mod gpu_canvas;

// The shared document can also record native hierarchy edits. Browser rows are selection-only.
mod lists {
    pub(super) enum TreeReparent {}
}

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Clone, Copy)]
enum HistoryDirection {
    Undo,
    Redo,
}

use gpu_canvas::{GpuCanvas, error};
use model::{DOCUMENT, Document, GROUP_SIZE, GROUPS};

const ROW_HEIGHT: f64 = 27.0;

struct Outliner {
    rows: Vec<usize>,
    collapsed: BTreeSet<usize>,
    axis: VirtualAxis,
}

impl Outliner {
    fn new() -> Self {
        let count = GROUPS * GROUP_SIZE;
        Self {
            rows: (0..count).collect(),
            collapsed: BTreeSet::new(),
            axis: Self::axis(count),
        }
    }

    fn axis(count: usize) -> VirtualAxis {
        VirtualAxis::new(count, 1, SizeModel::Uniform(ROW_HEIGHT)).expect("valid editor row height")
    }

    fn toggle(&mut self, id: usize) {
        let group = id / GROUP_SIZE;
        if !self.collapsed.remove(&group) {
            self.collapsed.insert(group);
        }
        self.rows.clear();
        for group in 0..GROUPS {
            let first = group * GROUP_SIZE;
            let count = if self.collapsed.contains(&group) {
                1
            } else {
                GROUP_SIZE
            };
            self.rows.extend(first..first + count);
        }
        self.axis = Self::axis(self.rows.len());
    }
}

#[derive(Serialize)]
struct OutlinerRow<'a> {
    id: usize,
    top: f64,
    name: &'a str,
    visible: bool,
    expanded: Option<bool>,
}

#[derive(Serialize)]
struct OutlinerWindow<'a> {
    rows: Vec<OutlinerRow<'a>>,
    height: f64,
    count: usize,
    selected: usize,
}

#[derive(Serialize)]
#[serde(tag = "kind", content = "value", rename_all = "lowercase")]
enum InspectorValue<'a> {
    Number(f64),
    Flag(bool),
    Text(&'a str),
    Color(String),
    Empty,
}

impl<'a> From<&'a Consensus<UiValue>> for InspectorValue<'a> {
    fn from(value: &'a Consensus<UiValue>) -> Self {
        match value {
            Consensus::Same(UiValue::F64(value)) => Self::Number(*value),
            Consensus::Same(UiValue::Bool(value)) => Self::Flag(*value),
            Consensus::Same(UiValue::Str(value)) => Self::Text(value),
            Consensus::Same(UiValue::Color(value)) => {
                let [r, g, b, _] = value.to_array().map(|linear| {
                    let srgb = if linear <= 0.003_130_8 {
                        linear * 12.92
                    } else {
                        linear.powf(1.0 / 2.4) * 1.055 - 0.055
                    };
                    (srgb.clamp(0.0, 1.0) * 255.0).round() as u8
                });
                Self::Color(format!("#{r:02x}{g:02x}{b:02x}"))
            }
            Consensus::SameNull => Self::Text(""),
            _ => Self::Empty,
        }
    }
}

#[derive(Serialize)]
struct InspectorRow<'a> {
    path: &'a str,
    label: &'a str,
    read_only: bool,
    reason: Option<&'a str>,
    value: InspectorValue<'a>,
    channels: Vec<(&'static str, InspectorValue<'a>)>,
    children: Vec<InspectorRow<'a>>,
}

impl<'a> From<&'a FieldView> for InspectorRow<'a> {
    fn from(field: &'a FieldView) -> Self {
        Self {
            path: &field.meta.path,
            label: &field.meta.label,
            read_only: field.read_only,
            reason: field.read_only_reason.as_deref(),
            value: (&field.value).into(),
            channels: field
                .channels
                .iter()
                .map(|channel| (channel.label, (&channel.value).into()))
                .collect(),
            children: field.children.iter().map(Self::from).collect(),
        }
    }
}

#[derive(Serialize)]
struct InspectorSection<'a> {
    label: &'a str,
    expanded: bool,
    fields: Vec<InspectorRow<'a>>,
}

#[wasm_bindgen]
pub struct StudioWorkbench {
    document: Document,
    inspector: InspectorController,
    outliner: Outliner,
    dock: docking::Docking,
    active: usize,
    selected: [TargetId; 1],
    camera: scene::Camera,
    revision: u32,
}

#[wasm_bindgen]
impl StudioWorkbench {
    #[wasm_bindgen(constructor)]
    pub fn new() -> std::result::Result<Self, JsError> {
        let mut studio = Self {
            document: Document::default(),
            inspector: InspectorController::default(),
            outliner: Outliner::new(),
            dock: docking::Docking::new()?,
            active: 0,
            selected: [TargetId(0)],
            camera: scene::Camera::default(),
            revision: 0,
        };
        studio.select(0);
        Ok(studio)
    }

    pub fn select(&mut self, id: usize) {
        if self.document.targets.objects.get(id).is_some() {
            self.active = id;
            self.selected = [TargetId(id as u64)];
            self.inspector.set_selection(DOCUMENT, self.selected);
            self.refresh();
        }
    }

    pub fn outliner(&self, offset: f64, viewport: f64) -> std::result::Result<JsValue, JsError> {
        let axis = &self.outliner.axis;
        let frame = axis.begin_frame(offset, viewport, ScrollAnchor::Start);
        let plan = axis.plan(&frame, 3, &[], &[]);
        let rows = plan
            .window
            .map(|index| {
                let id = self.outliner.rows[index];
                let object = &self.document.targets.objects[id];
                OutlinerRow {
                    id,
                    top: axis.prefix(index),
                    name: &object.name,
                    visible: object.visible,
                    expanded: id
                        .is_multiple_of(GROUP_SIZE)
                        .then(|| !self.outliner.collapsed.contains(&(id / GROUP_SIZE))),
                }
            })
            .collect();
        serialize(&OutlinerWindow {
            rows,
            height: axis.total_size(),
            count: axis.item_count(),
            selected: self.active,
        })
    }

    pub fn toggle_group(&mut self, id: usize) {
        if id < GROUPS * GROUP_SIZE && id.is_multiple_of(GROUP_SIZE) {
            self.outliner.toggle(id);
            if self.outliner.rows.binary_search(&self.active).is_err() {
                self.select(id);
            }
        }
    }

    pub fn step_selection(&mut self, delta: i32, offset: f64, viewport: f64) -> f64 {
        let index = self
            .outliner
            .rows
            .binary_search(&self.active)
            .unwrap_or_default();
        let next = index
            .saturating_add_signed(delta as isize)
            .min(self.outliner.rows.len() - 1);
        self.select(self.outliner.rows[next]);
        self.outliner
            .axis
            .scroll_to_index(next, ScrollAlign::Nearest, offset, viewport)
            .unwrap_or(offset)
    }

    pub fn active_name(&self) -> String {
        self.document.targets.objects[self.active].name.clone()
    }

    pub fn inspector(&self) -> std::result::Result<JsValue, JsError> {
        let view = self.inspector.view();
        let sections: Vec<_> = view
            .sections
            .iter()
            .map(|section| InspectorSection {
                label: &section.id.0,
                expanded: section.expanded,
                fields: section.fields.iter().map(InspectorRow::from).collect(),
            })
            .collect();
        serialize(&sections)
    }

    pub fn filter(&mut self, query: &str) {
        self.inspector.set_filter(query);
    }

    pub fn toggle_section(&mut self, name: &str) {
        self.inspector.toggle_section(&GroupId(name.into()));
    }

    pub fn edit(
        &mut self,
        path: &str,
        channel: Option<u8>,
        kind: &str,
        value: &str,
    ) -> std::result::Result<(), JsError> {
        let value = match kind {
            "number" => value
                .parse::<f64>()
                .ok()
                .filter(|value| value.is_finite())
                .map(UiValue::F64),
            "flag" => value.parse::<bool>().ok().map(UiValue::Bool),
            "text" => Some(value.into()),
            "color" => value
                .strip_prefix('#')
                .filter(|hex| hex.len() == 6)
                .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                .map(|rgb| {
                    UiValue::Color(Color::from_srgb8(
                        (rgb >> 16) as u8,
                        (rgb >> 8) as u8,
                        rgb as u8,
                        255,
                    ))
                }),
            _ => None,
        }
        .ok_or_else(|| error("Invalid field value"))?;
        let channel = channel.and_then(|index| VectorChannel::from_index(index as usize));
        self.document
            .edit(|sink| self.inspector.write_field(path, channel, value, sink))
            .map_err(|issue| error(issue.message))?;
        self.refresh();
        Ok(())
    }

    pub fn history(&mut self, redo: bool) -> std::result::Result<bool, JsError> {
        let direction = if redo {
            HistoryDirection::Redo
        } else {
            HistoryDirection::Undo
        };
        let changed = self
            .document
            .replay(direction, |edit| match *edit {})
            .map_err(error)?;
        if changed {
            self.refresh();
        }
        Ok(changed)
    }

    pub fn orbit(&mut self, dx: f32, dy: f32) {
        self.camera.orbit(dx, dy);
        self.invalidate();
    }

    pub fn zoom(&mut self, dy: f32) {
        self.camera.zoom(dy);
        self.invalidate();
    }

    pub fn reset_camera(&mut self) {
        self.camera = scene::Camera::default();
        self.invalidate();
    }

    pub fn dock_layout(
        &mut self,
        width: f64,
        height: f64,
    ) -> std::result::Result<JsValue, JsError> {
        serialize(&self.dock.solve(width, height)?)
    }

    pub fn dock_command(&mut self, action: &str, item: u32) -> std::result::Result<(), JsError> {
        self.dock.command(action, item)
    }

    pub fn dock_begin(
        &mut self,
        handle: &str,
        index: usize,
        x: f64,
        y: f64,
    ) -> std::result::Result<(), JsError> {
        self.dock.begin(handle, index, x, y)
    }

    pub fn dock_move(&mut self, x: f64, y: f64) -> std::result::Result<(), JsError> {
        self.dock.move_to(x, y)
    }

    pub fn dock_end(&mut self, commit: bool) -> std::result::Result<(), JsError> {
        self.dock.end(commit)
    }

    pub fn dock_adjust(&mut self, index: usize, delta: f64) -> std::result::Result<(), JsError> {
        self.dock.adjust(index, delta)
    }
}

impl StudioWorkbench {
    fn refresh(&mut self) {
        self.inspector.refresh(&self.document.targets);
        self.invalidate();
    }

    fn invalidate(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }
}

fn serialize(value: &impl Serialize) -> std::result::Result<JsValue, JsError> {
    serde_wasm_bindgen::to_value(value).map_err(error)
}

#[wasm_bindgen]
pub struct StudioViewport {
    output: GpuCanvas,
    scene: scene::SceneGpu,
    renderer: WgpuUiRenderer,
    pass: UiPassState,
    list: DrawList,
    target: PassTargetKey,
    last: Option<u32>,
}

#[wasm_bindgen]
impl StudioViewport {
    pub async fn create(canvas: HtmlCanvasElement) -> std::result::Result<StudioViewport, JsError> {
        let output = GpuCanvas::create(canvas, scene::EXTENT).await?;
        let validation = output
            .device
            .push_error_scope(wgpu::ErrorFilter::Validation);
        let mut renderer = WgpuUiRenderer::new(&output.device, &output.adapter).map_err(error)?;
        let scene = scene::SceneGpu::new(&output.device, &mut renderer)
            .await
            .map_err(error)?;
        let pass = renderer.create_pass_state();
        if let Some(failure) = validation.pop().await {
            return Err(error(failure));
        }
        let target = PassTargetKey::new(output.format);
        let mut list = DrawList::new();
        let [width, height] = scene::EXTENT.map(|value| value as f32);
        list.push_external_texture(
            Rect::new(0.0, 0.0, width, height),
            scene::TEXTURE,
            UvRect::FULL,
            Color::WHITE,
            Default::default(),
        );
        Ok(Self {
            output,
            scene,
            renderer,
            pass,
            list,
            target,
            last: None,
        })
    }

    pub fn present(&mut self, app: &StudioWorkbench) -> std::result::Result<bool, JsError> {
        self.output.check()?;
        if self.last == Some(app.revision) {
            return Ok(true);
        }
        let [width, height] = scene::EXTENT.map(|value| value as f32);
        let surface = UiSurface::ScreenOverlay {
            width,
            height,
            scale_factor: 1.0,
        };
        let presented = self.output.frame(|view| {
            let mut encoder = self
                .output
                .device
                .create_command_encoder(&Default::default());
            self.scene.draw(
                &self.output.queue,
                &mut encoder,
                &app.camera,
                &app.document.targets.objects,
                app.active,
                &app.selected,
            );
            self.renderer.mark_texture_updated(scene::TEXTURE);
            self.renderer
                .prepare(
                    &mut self.pass,
                    &self.output.queue,
                    &self.list,
                    self.target,
                    surface,
                )
                .map_err(error)?;
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    ..Default::default()
                });
                self.renderer
                    .render_screen(&self.pass, &mut UiRenderPass::new(&mut pass, scene::EXTENT))
                    .map_err(error)?;
            }
            self.output.queue.submit([encoder.finish()]);
            Ok(())
        })?;
        if presented {
            self.last = Some(app.revision);
        }
        Ok(presented)
    }

    pub fn invalidate(&mut self) {
        self.last = None;
    }
}
