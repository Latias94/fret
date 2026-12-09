# Downstream integration receipt

The **Grayscale Proof Workbench** ran as a standalone Cargo package outside the Fret
workspace against `0e44f35f7d4aa0aad1be6b729c6c4cb00b5d9b62`. It renders eight keyed
tone samples, edits the proof through numeric controls, compares it with the source,
and keeps Undo and Redo on the document. The application was written for this trial
and uses public Rust APIs through local path dependencies. Volunteer or published
third-party adoption under Plan 19c still needs its own evidence.
[Plan 19, downstream trial](plans/19-api-hardening-typed-actions-and-downstream-ecosystem-bridges.md#track-19c--non-wgpu-c-abi-fret-ffi--external-downstream-ecosystem-bridges)

## Embed and driver

On headless arm64 macOS 27.2.1 with Rust and Cargo 1.100.0, the application mounted the
Native source with `CompiledModule::mount` and `BaseRuntime::attach`. It extracted the
draw list with `UiSurfaceRuntime` and rasterized a 480 × 346 sRGB PNG at 1× with
`fret-cpu`. The one-shot binary accepts `Label=Number` on the command line. It sends a
semantic request through `BaseRuntime`, drains the resulting `UiAction::SetPath`, and
acknowledges the edit after updating the document.
[Engine integration](engine-integration.md#the-four-stage-frame-loop)

The `.fret` `Adjustment` template supplies the skin and two-way binding for each
`drag_number`. The application's Rust `proof_compare` tag binds a required trigger through
`MountedParts` and uses `ControlProjector` to expose a checked switch and drive its style.
A `.fret` click handler emits `proof.compare`, and the document republishes either the
source samples or the adjusted proof. Its history handles `Begin`, cumulative `Live`,
`Commit`, and `Cancel` using the surface, seat, transaction and field as the gesture key.
[Control contracts](adr/0012-skin-agnostic-controls.md) · [Edit settlement and Undo](adr/0011-host-settled-edits.md)

| Command | Exit and observation |
| --- | --- |
| `cargo build --locked --offline --manifest-path kits/Cargo.toml -p fret-cli --bin fret` | `0`, built the stock CLI. The first attempt was interrupted with `130` after shared `sccache` stalled. An isolated scratch `sccache` instance completed the build. |
| `fret drive` | `1`, `fret: unknown command "drive"`. |
| `fret add @proof/ramp --mode import --dest vendor --from registry` | `0`, installed the package consumed by the workbench. |
| `fret fmt --check workbench.fret registry/ramp.fret` | `0` for the baseline. The workbench format check also passed after each field addition. |
| `fret check @proof/ramp/ramp.fret --entry Ramp --deny-warnings` | `0`, also after upgrade. |
| `fret check workbench.fret --entry Workbench --deny-warnings --format json` | `1`, `E022_UNKNOWN_TAG` for `proof_compare`. The stock CLI uses its standard descriptors. The application and driver both compile the entry with the application's registered tag. |
| `cargo build --offline` in the application | `0`, resolved the standalone lock and built the first embed. Subsequent application runs used `--locked`. |
| `cargo run --locked --offline -- artifacts/first.png` and `cargo run --locked --offline -- artifacts/first-edit.png Exposure=0.5` | `0` for each. Both drew 22 CPU commands. The initial render recorded zero Undo entries and the editing run recorded one. |
| `PROOF_FIELDS=1`, `2`, then `3` with `cargo test --locked --offline --test drive -- --nocapture` | `0` at each stage, one integration test passed each time. |

The public Rust driver in `fret-test` mounted the same source, controller and document
model in a live, in-process headless harness. The driver joined CPU pixels and AccessKit
semantics under one capture epoch, then dispatched semantic and synthetic pointer input.
Semantic Invoke checked Compare source and changed the sampled gray from `90` to `64`.
A coordinate click restored `90`. Reusing the first capture returned `StaleCapture`.
A relative drag delivered `Begin`, two `Live` samples and `Commit`, moved Exposure from
`0.50` to `0.76`, and produced one Undo entry. Undo restored `0.50`. A subsequent drag
cancel restored `0.50` with Undo and Redo depths still at `(1, 1)`. Native windows,
OS accessibility and pointer delivery, and GPU rendering require a separate run.
[Driver implementation](../kits/fret-test/src/driver.rs) · [Plan 16, CLI protocol](plans/16-deterministic-driver-pro-input-and-cross-platform-benchmarks.md#track-16a--fret-drive--cua-driver-inspired-unified-observation--action-protocol)

For hot reload the harness rewrote the installed `ramp.fret` on disk. The host refreshed
actual file bytes into `MemoryAssetProvider` and explicitly signaled the changed URI.
`LiveBlueprint::reload_with` rejected a truncated file. The old caption and sampled gray
were still visible and Exposure retained focus. `BaseRuntime::reload_with_mount_deltas`
published the repair, and the next frame showed `Live proof ramp`. The driver
asserted the same surface root, comparison trigger, focused node, Exposure value and
Undo and Redo depths. The first repair attempt shifted focus to Compare source. Explicit
handles on the `Adjustment` call, `drag_number` and `text_input` preserved focus in the
replay. The harness simulated the save notification. The CPU PNGs show the initial and
edited ramp, the checked source comparison, and the repaired caption with Exposure focused.
[Reload API](../crates/fret-data/src/hot_reload.rs)

## Cost of adding an Undo-capable field

The initial document had Exposure. Each subsequent edit added a field to the existing
host history and numeric template. The same driver scenario ran against each successive
source state and asserted a real edit, one accepted write receipt, Undo, Redo, and a sampled
ramp pixel. For each field the control value followed `0 → 0.5 → 0 → 0.5`. The sampled gray
followed `64 → 90 → 64 → 90` for Exposure, `64 → 32 → 64 → 32` for Contrast, and
`64 → 96 → 64 → 96` for Lift.

| Addition | `src/model.rs` | `workbench.fret` | Files touched | Lines added / removed |
| --- | --- | --- | ---: | ---: |
| Contrast | Three-line registration and contrast closure | Typed `extern` and `Adjustment` call | 2 | +5 / −0 |
| Lift | Registration with the lift formula | Typed `extern` and `Adjustment` call | 2 | +3 / −0 |

The replay compared file snapshots before and after each addition with a zero-context
unified diff. It counted physical source lines after `cargo fmt --package proof-workbench`,
its `-- --check` pass, and `fret fmt --check workbench.fret` all returned `0`. Each
addition used two lines of `.fret` binding boilerplate. The initial replay's format check
returned `1` because `rustfmt` 1.11.0 wrapped the Contrast closure. The final count
includes a Rust registration line, a formula line and closing delimiters. Lift's Rust
line combines the registration and formula. The common history, model publication,
control template and predeclared driver assertions were in place before measurement.

## Native CST upgrade

The workbench read its installed module using `fret-lock.json`. The trial wrote the
upstream releases to a local registry directory. The Import baseline was `@proof/ramp`
1.0.0. The local edit changed `&strip.width` from `320px` to `332px` and inserted
`// Match the width of the proof rail.` Version 2.0.0 changed the caption from `Proof ramp`
to `Calibrated ramp` and the swatch height from `34px` to `40px`.
[CLI upgrade guide](../kits/fret-cli/README.md#install-a-registry-recipe) · [Native source contracts](fret-language-spec.md#44-source-and-edit-contracts)

| Command | Exit / JSON status | Verified effect |
| --- | --- | --- |
| `fret upgrade @proof/ramp --apply --from registry --format json` with an upstream `312px` width edit | `1 / conflict` | `edit_edit` at `template Ramp → node col → &strip → width`. The snapshots of `vendor/`, `.fret-upgrade/` and `fret-lock.json` matched byte for byte. |
| Same apply with local `width: true` and the compatible upstream | `1 / failed` | Staged candidate failed type validation, `expected Length`. The installation and metadata snapshot matched byte for byte. |
| `fret diff @proof/ramp --from registry --format json` | `0 / different` | Reported local drift. The installation and metadata snapshot matched. |
| `fret upgrade @proof/ramp --plan --from registry --format json` | `0 / planned` | Identified 1.0.0 → 2.0.0 and the Native CST addresses for the independent edits. The installation and metadata snapshot matched. |
| `fret upgrade @proof/ramp --apply --from registry --format json` | `0 / applied` | The lock selected the planned generation. The installed bytes matched the expected merge exactly, including the local comment and width. The old generation's authored bytes were preserved. |
| Same apply again | `0 / no_op` | The post-apply installation and metadata snapshot matched. |
| `fret upgrade @proof/ramp --rollback --format json` | `0 / rolled_back` | Restored the prior lock bytes, source directory and source bytes. |

All three `cargo run --locked --offline -- <output.png>` invocations exited `0`.
Each opened the active generation from scratch. The upgraded PNG showed the new caption
and taller swatches. Rollback rendered a PNG byte-identical to the pre-upgrade frame.

| PNG | SHA-256 |
| --- | --- |
| `before-upgrade.png` | `704478d9cbf8f145258e4b88de070b35ab99326f93ed9891e34b1360306a1b27` |
| `upgraded.png` | `792e5b45fe79062f363f606e4723ac914a93b31c66e9e3db0cbc1b0d0195f247` |
| `rolled-back.png` | `704478d9cbf8f145258e4b88de070b35ab99326f93ed9891e34b1360306a1b27` |

## Reproduce

Use a POSIX shell, Python 3.9 or later, a checkout of the recorded commit, and a scratch
directory outside it. Set `FRET_REPO` to the checkout, `RECEIPT` to this Markdown file
and `SCRATCH_ROOT` to the scratch directory. With an empty Cargo cache, fetch the kits
dependencies first with `cargo fetch --locked --manifest-path "$FRET_REPO/kits/Cargo.toml"`.
The commands extract the baseline inputs, seed Cargo from the kits lock and replay the
trial offline. Each replay has its own Cargo target directory. The application and its
command logs and PNGs are written under the trial directory.

```sh
set -eu
export FRET_REPO RECEIPT SCRATCH_ROOT
mkdir -p "$SCRATCH_ROOT/ephemeral"
PROOF_TRIAL=$(mktemp -d "$SCRATCH_ROOT/ephemeral/proof-workbench.XXXXXX")
export PROOF_TRIAL
export CARGO_TARGET_DIR="$PROOF_TRIAL/target"
export CARGO_INCREMENTAL=0

python3 - <<'PY'
import json
import os
from pathlib import Path
import re
import shutil
import subprocess

repo = Path(os.environ['FRET_REPO']).resolve()
trial = Path(os.environ['PROOF_TRIAL']).resolve()
head = subprocess.check_output(['git', '-C', str(repo), 'rev-parse', 'HEAD'], text=True).strip()
assert head == '0e44f35f7d4aa0aad1be6b729c6c4cb00b5d9b62', head
assert not trial.is_relative_to(repo), trial
receipt = Path(os.environ['RECEIPT']).read_text()
pattern = r'^<!-- trial-file ([\w./-]+) -->\n```[^\n]*\n(.*?)^```$'
files = dict(re.findall(pattern, receipt, re.MULTILINE | re.DOTALL))
assert set(files) == {
    'Cargo.toml', 'src/lib.rs', 'src/main.rs', 'src/model.rs',
    'tests/drive.rs', 'workbench.fret', 'registry/ramp.fret', 'run_trial.py',
}
for name, source in files.items():
    path = trial / name
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(source.replace('@FRET_REPO@', json.dumps(str(repo), ensure_ascii=False)[1:-1]))
shutil.copyfile(repo / 'kits/Cargo.lock', trial / 'Cargo.lock')
PY

cargo build --locked --offline --manifest-path "$FRET_REPO/kits/Cargo.toml" -p fret-cli --bin fret
cd "$PROOF_TRIAL"
python3 -u run_trial.py
```

<details>
<summary>Trial sources and assertions</summary>


<!-- trial-file Cargo.toml -->
```toml
[package]
name = "proof-workbench"
version = "0.1.0"
edition = "2024"
publish = false

[dependencies]
fret-base = { path = "@FRET_REPO@/crates/fret-base" }
fret-core = { path = "@FRET_REPO@/crates/fret-core", features = ["bundled-fonts"] }
fret-cpu = { path = "@FRET_REPO@/crates/fret-cpu" }
fret-data = { path = "@FRET_REPO@/crates/fret-data" }
fret-render = { path = "@FRET_REPO@/crates/fret-render" }
png = "0.18"
serde_json = "1"

[dev-dependencies]
fret-test = { path = "@FRET_REPO@/kits/fret-test" }

[profile.dev.package.taffy]
opt-level = 3

[profile.dev.package.parley]
opt-level = 2

[profile.dev.package.parley_engine]
opt-level = 2

[profile.dev.package.harfrust]
opt-level = 2

[profile.dev.package.skrifa]
opt-level = 2

[profile.dev.package.fontique]
opt-level = 2

[profile.dev.package.swash]
opt-level = 2

[profile.dev.package.zeno]
opt-level = 2

[profile.dev.package.read-fonts]
opt-level = 2

[profile.dev.package.png]
opt-level = 2

[profile.dev.package.flate2]
opt-level = 2

[profile.dev.package.miniz_oxide]
opt-level = 2

[profile.dev.package.fret-syntax]
opt-level = 1

[profile.dev.package.fret-cpu]
opt-level = 1
```

<!-- trial-file workbench.fret -->
```fret
@fret(1)

import { Ramp, Sample } from "@proof/ramp/ramp.fret"

extern exposure: Number = "proof.exposure"
extern readonly samples: List<Sample> = "proof.samples"
action compare() = "proof.compare"
action undo() = "proof.undo"
action redo() = "proof.redo"

style (.tool) {
    bg: #293946
    color: #edf3f5
    radius: 5px
    height: 32px
    padding: 6px
    :hover {
        bg: #354e5b
    }
    :checked {
        bg: #365f59
    }
    :focus-visible {
        ring-width: 2px
        ring-color: #a8e6da
    }
}

template Adjustment {
    param label: String
    param inout ! setting: Number
    row {
        align-items: "center"
        gap: 8px
        text(label) {
            width: 100px
            color: #e1ebef
        }
        drag_number &number {
            value <=> setting
            min: -1.0
            max: 1.0
            step: 0.05
            drag-speed: 0.01
            precision: 2
            relative: true
            hide-scrub-cursor: false
            row {
                gap: 6px
                text_input &editor @part(input) {
                    aria-label: label
                    width: 110px
                    height: 30px
                    padding: 5px
                    bg: #202f3c
                    color: #eff6f9
                }
                box @part(handle) {
                    width: 40px
                    height: 30px
                    bg: #344e5e
                    justify-content: "center"
                    align-items: "center"
                    cursor: "ew-resize"
                    text("Drag") {
                        color: #eff6f9
                        pointer-filter: "ignore-tree"
                    }
                }
            }
        }
    }
}

export template Workbench {
    col &workbench {
        key: "workbench"
        width: 480px
        height: 346px
        padding: 22px
        gap: 10px
        bg: #15212b
        text("Grayscale proof") {
            color: #f1f5f8
            font-size: 24px
        }
        Ramp(colors: samples)
        Adjustment &exposure(label: "Exposure", setting <=> exposure)
        row {
            gap: 8px
            proof_compare &compare {
                key: "compare"
                button &compare_toggle @part(trigger) {
                    key: "compare-toggle"
                    class: "tool"
                    label: "Compare source"
                    width: 144px
                    on click => emit compare()
                }
            }
            button {
                class: "tool"
                label: "Undo"
                width: 70px
                on click => emit undo()
            }
            button {
                class: "tool"
                label: "Redo"
                width: 70px
                on click => emit redo()
            }
        }
    }
}
```

<!-- trial-file registry/ramp.fret -->
```fret
@fret(1)

export struct Sample {
    id: RowKey
    color: Color
}

export template Ramp {
    param colors: List<Sample>
    col {
        gap: 4px
        text &ramp_title("Proof ramp") {
            key: "ramp-title"
            color: #bbced6
        }
        row &strip {
            key: "strip"
            width: 320px
            gap: 2px
            for shade in (colors) key (shade.id) {
                box {
                    width: 38px
                    height: 34px
                    bg: shade.color
                }
            }
        }
    }
}
```

<!-- trial-file src/lib.rs -->
```rust
#![forbid(unsafe_code)]

pub mod model;

use std::{error::Error, fs, io, path::Path, sync::Arc};

use fret_base::{
    BaseRuntime, CONTROL_TAGS, ControlProjector, MountedParts, PartId, Projection, ProjectionSpec,
};
use fret_core::{
    NodeId, PseudoState, UiAction, UiTree,
    semantics::{ControlSemantics, SemanticsActions, SemanticsRole},
};
use fret_data::{
    DataStore, UiBlueprint,
    asset::{AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, load_blueprint},
    hot_reload::{LiveBlueprint, ReloadOutcome},
    patch::{CustomTagSpec, MountOptions, MountedBlueprint},
    schema::PartSpec,
};

use model::Document;

pub type Result<T> = std::result::Result<T, Box<dyn Error>>;
pub const SIZE: (u32, u32) = (480, 346);
pub const PACKAGE: &str = "@proof/ramp";
pub const RAMP: &str = "@proof/ramp/ramp.fret";
const ENTRY: &str = "workbench.fret";
const TRIGGER: PartId = PartId("trigger");
const PROJECTIONS: &[ProjectionSpec] = &[ProjectionSpec {
    part: Some(TRIGGER),
    role: SemanticsRole::Switch,
    pseudo_states: PseudoState::CHECKED,
    state_attrs: &[],
}];
const COMPARE: CustomTagSpec = CustomTagSpec::new("proof_compare", &[])
    .with_parts(&[PartSpec::required(TRIGGER.0)])
    .with_control_metadata(&[], PROJECTIONS);

pub struct Assets {
    provider: MemoryAssetProvider,
    live: LiveBlueprint,
}

impl Assets {
    pub fn load(root: &Path) -> Result<(Self, UiBlueprint)> {
        let mut provider = MemoryAssetProvider::default();
        refresh(&mut provider, root)?;
        let entry = AssetUri::new(ENTRY)?;
        let LoadOutcome::Ready(blueprint) = load_blueprint(&mut provider, &entry)? else {
            return Err(io::Error::other("the source is pending").into());
        };
        let live = LiveBlueprint::new(entry, &blueprint);
        Ok((Self { provider, live }, blueprint))
    }

    pub fn reload(
        &mut self,
        root: &Path,
        changed: &str,
        tree: &mut UiTree,
        store: &mut DataStore,
        base: &mut BaseRuntime,
        mount: &mut MountedBlueprint,
        compare: &mut Compare,
    ) -> Result<ReloadOutcome> {
        if !self.live.watches(&AssetUri::new(changed)?) {
            return Err(io::Error::other("unexpected reload URI").into());
        }
        refresh(&mut self.provider, root)?;
        let surface = mount.root();
        Ok(self.live.reload_with(
            &mut self.provider,
            tree,
            surface,
            store,
            mount,
            |tree, store, mount, blueprint| {
                base.reload_with_mount_deltas(
                    tree,
                    store,
                    mount,
                    blueprint,
                    |tree, _, mount, delta| {
                        compare.parts.sync(tree, mount, delta, &compare.projector);
                    },
                )
            },
        )?)
    }
}

pub fn ramp_file(root: &Path) -> Result<std::path::PathBuf> {
    let lock: serde_json::Value = serde_json::from_slice(&fs::read(root.join("fret-lock.json"))?)?;
    let directory = lock["packages"][PACKAGE]
        .as_str()
        .ok_or_else(|| io::Error::other("ramp is not installed"))?;
    Ok(root.join(directory).join("ramp.fret"))
}

fn refresh(provider: &mut MemoryAssetProvider, root: &Path) -> Result<()> {
    for (uri, file) in [(ENTRY, root.join(ENTRY)), (RAMP, ramp_file(root)?)] {
        provider.insert(uri, AssetBytes::Shared(fs::read(file)?.into()))?;
    }
    Ok(())
}

pub fn compiled(blueprint: UiBlueprint) -> Result<Arc<fret_data::patch::CompiledModule>> {
    let mut tags = CONTROL_TAGS.to_vec();
    tags.push(COMPARE);
    Ok(blueprint.compile(&tags)?)
}

pub fn options() -> MountOptions {
    MountOptions {
        track_changes: true,
        ..Default::default()
    }
}

pub struct Compare {
    parts: MountedParts,
    projector: ControlProjector,
}

impl Compare {
    pub fn attach(tree: &mut UiTree, mount: &MountedBlueprint) -> Result<Self> {
        let root = tree
            .find_by_key(mount.root(), "compare")
            .ok_or_else(|| io::Error::other("missing compare control"))?;
        Ok(Self {
            parts: MountedParts::new(tree, mount, root, &COMPARE),
            projector: ControlProjector::with_channel(tree, "proof.compare"),
        })
    }

    pub fn publish(&self, tree: &mut UiTree, doc: &Document) {
        if let Some(trigger) = self.parts.part(TRIGGER) {
            let mut pseudo = PseudoState::empty();
            pseudo.set(PseudoState::CHECKED, doc.source_view());
            self.projector.project_part(
                tree,
                &self.parts,
                PROJECTIONS,
                trigger,
                Some(TRIGGER),
                Projection {
                    pseudo,
                    semantics: ControlSemantics {
                        actions: SemanticsActions::ACTIVATE,
                        ..Default::default()
                    },
                    ..Default::default()
                },
            );
        }
    }
}

pub fn settle(
    doc: &mut Document,
    compare: &Compare,
    tree: &mut UiTree,
    store: &mut DataStore,
    base: &mut BaseRuntime,
    actions: &[UiAction],
) -> usize {
    let mut receipts = 0;
    for action in actions {
        if let Some(outcome) = doc.apply(store, action)
            && let Some(key) = base.edit_key_for_action(action)
            && base.acknowledge_write(tree, store, key, outcome)
        {
            receipts += 1;
        }
    }
    compare.publish(tree, doc);
    receipts
}

pub fn node(tree: &UiTree, root: NodeId, key: &str) -> Result<NodeId> {
    tree.find_by_key(root, key)
        .ok_or_else(|| io::Error::other(format!("missing key {key}")).into())
}
```

<!-- trial-file src/main.rs -->
```rust
#![forbid(unsafe_code)]

use std::{env, fs::File, io, path::Path};

use fret_base::{BaseRuntime, UiSurfaceRuntime};
use fret_core::{
    SeatId, UiTree,
    layout::ViewportMetrics,
    paint::PaintCache,
    semantics::{SemanticActionRequest, SemanticsActions, SemanticsRole},
    text::TextLayoutCache,
};
use fret_cpu::{CpuTarget, CpuUiRenderer};
use fret_data::{
    DataStore,
    frame::{SurfaceFrame, SurfaceFrameInput},
};
use fret_render::{DamageRegion, DrawList};
use proof_workbench::{Assets, Compare, Result, SIZE, compiled, model::Document, options, settle};

fn main() -> Result<()> {
    let mut args = env::args().skip(1);
    let output = args.next().unwrap_or_else(|| "proof.png".into());
    let (_, blueprint) = Assets::load(Path::new("."))?;
    let (mut tree, mut store, mut base) = (UiTree::new(), DataStore::new(), BaseRuntime::default());
    let mut doc = Document::new(&mut store);
    let mut mount = compiled(blueprint)?.mount(&mut tree, &mut store, "Workbench", options())?;
    base.attach(&mut tree, &mut store, &mount)?;
    let compare = Compare::attach(&mut tree, &mount)?;
    compare.publish(&mut tree, &doc);

    let (width, height) = SIZE;
    let mut text = TextLayoutCache::with_bundled_fonts();
    let mut paint = PaintCache::new();
    let mut list = DrawList::new();
    let root = mount.root();
    let input = SurfaceFrameInput::new(
        root,
        ViewportMetrics::new([width as f32, height as f32]),
        1.0,
        0.0,
    );
    let mut draw = |tree: &mut UiTree,
                    store: &mut DataStore,
                    base: &mut BaseRuntime,
                    mount: &mut fret_data::patch::MountedBlueprint| {
        let frame = SurfaceFrame {
            tree,
            store,
            text: &mut text,
            paint_cache: &mut paint,
            draw_list: &mut list,
        };
        UiSurfaceRuntime::new(frame, base).step(input, [mount])
    };
    draw(&mut tree, &mut store, &mut base, &mut mount)?;
    for setting in args {
        let (label, number) = setting
            .split_once('=')
            .ok_or_else(|| io::Error::other("expected Label=Number"))?;
        let value: f64 = number.parse()?;
        if !value.is_finite() {
            return Err(io::Error::other("expected a finite adjustment").into());
        }
        let target = mount
            .live_nodes()
            .find(|&id| {
                tree.semantic_node(id).is_some_and(|item| {
                    item.role == SemanticsRole::SpinButton && item.label.as_deref() == Some(label)
                })
            })
            .ok_or_else(|| io::Error::other(format!("unknown field {label:?}")))?;
        let request =
            SemanticActionRequest::new(&tree, target, SemanticsActions::SET_VALUE, Some(value));
        base.dispatch_semantic(&mut tree, &mut store, root, SeatId::PRIMARY, request)
            .ok_or_else(|| io::Error::other("the control rejected that edit"))?;
        let batch = store.publish_frame(&mut tree, [&mut mount])?;
        let actions: Vec<_> = batch.into_actions().collect();
        let receipts = settle(
            &mut doc, &compare, &mut tree, &mut store, &mut base, &actions,
        );
        if receipts != 1 {
            return Err(io::Error::other("the edit did not settle").into());
        }
        draw(&mut tree, &mut store, &mut base, &mut mount)?;
    }

    let mut pixels = vec![0; (width * height * 4) as usize];
    let target = CpuTarget {
        pixels: &mut pixels,
        width,
        height,
        stride: width as usize * 4,
        format: Default::default(),
        scale_factor: 1.0,
    };
    let stats = CpuUiRenderer::new().render(&list, target, DamageRegion::FULL, &text)?;
    let mut png = png::Encoder::new(File::create(output)?, width, height);
    png.set_color(png::ColorType::Rgba);
    png.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
    png.write_header()?.write_image_data(&pixels)?;
    println!(
        "{width}x{height}, {} CPU commands drawn, {} undo entries",
        stats.commands_drawn,
        doc.history().0
    );
    Ok(())
}
```

<!-- trial-file src/model.rs -->
```rust
use std::collections::{BTreeMap, HashMap};

use fret_base::WriteOutcome;
use fret_core::{EditPhase, SeatId, SurfaceOrigin, TransactionId, UiAction};
use fret_data::{DataStore, PathId, PathKey, UiValue};
use fret_render::Color;

const TONES: [(&str, f64); 8] = [
    ("black", 0.0),
    ("deep-shadow", 0.125),
    ("shadow", 0.25),
    ("low-mid", 0.375),
    ("mid", 0.5),
    ("high-mid", 0.625),
    ("highlight", 0.75),
    ("white", 1.0),
];
type Transform = fn(f64, f64) -> f64;
const ADJUSTMENTS: &[(&str, Transform)] = &[
    // Apply adjustments in the order shown in the workbench.
    ("proof.exposure", |tone, value| tone * value.exp2()),
];

struct Field {
    key: PathKey<f64>,
    value: f64,
    transform: Transform,
}

#[derive(Clone, Copy)]
struct Edit {
    index: usize,
    before: f64,
    after: f64,
}

type Gesture = (SurfaceOrigin, SeatId, TransactionId, PathId);

pub struct Document {
    fields: Vec<Field>,
    samples: PathId,
    source_view: bool,
    gestures: HashMap<Gesture, f64>,
    undo: Vec<Edit>,
    redo: Vec<Edit>,
}

impl Document {
    pub fn new(store: &mut DataStore) -> Self {
        let doc = Self {
            fields: ADJUSTMENTS
                .iter()
                .map(|&(name, transform)| Field {
                    key: store.key(name),
                    value: 0.0,
                    transform,
                })
                .collect(),
            samples: store.path("proof.samples"),
            source_view: false,
            gestures: HashMap::new(),
            undo: Vec::new(),
            redo: Vec::new(),
        };
        doc.publish(store);
        doc
    }

    pub fn source_view(&self) -> bool {
        self.source_view
    }

    pub fn history(&self) -> (usize, usize) {
        (self.undo.len(), self.redo.len())
    }

    pub fn publish(&self, store: &mut DataStore) {
        for field in &self.fields {
            let _ = store.set_typed(field.key, field.value);
        }
        let colors = TONES.map(|(id, tone)| {
            let tone = if self.source_view {
                tone
            } else {
                self.fields
                    .iter()
                    .fold(tone, |level, field| (field.transform)(level, field.value))
            };
            let gray = (tone.clamp(0.0, 1.0) * 255.0).round() as u8;
            UiValue::Object(
                [
                    ("id".into(), UiValue::Str(id.into())),
                    (
                        "color".into(),
                        UiValue::Color(Color::from_srgb8(gray, gray, gray, 255)),
                    ),
                ]
                .into_iter()
                .collect::<BTreeMap<_, _>>()
                .into(),
            )
        });
        let _ = store.set(self.samples, UiValue::List(colors.to_vec().into()));
    }

    pub fn apply(&mut self, store: &mut DataStore, action: &UiAction) -> Option<WriteOutcome> {
        match action {
            UiAction::Trigger { action, .. } => match store.action_interner().resolve(*action) {
                Some("proof.compare") => self.source_view = !self.source_view,
                Some("proof.undo") => {
                    if let Some(edit) = self.undo.pop() {
                        self.fields[edit.index].value = edit.before;
                        self.redo.push(edit);
                    }
                }
                Some("proof.redo") => {
                    if let Some(edit) = self.redo.pop() {
                        self.fields[edit.index].value = edit.after;
                        self.undo.push(edit);
                    }
                }
                _ => return None,
            },
            UiAction::SetPath {
                path,
                mode,
                phase,
                surface,
                seat,
                tx,
                channel: None,
                ..
            } => {
                let index = self
                    .fields
                    .iter()
                    .position(|field| field.key.id() == *path)?;
                let field = &mut self.fields[index];
                let gesture = (*surface, *seat, *tx, *path);
                let baseline = self.gestures.get(&gesture).copied().unwrap_or(field.value);
                let proposed = mode.apply_to(&UiValue::F64(baseline))?.as_f64()?;
                let accepted = proposed.clamp(-1.0, 1.0);
                match phase {
                    EditPhase::Begin => {
                        self.gestures.insert(gesture, field.value);
                    }
                    EditPhase::Live => field.value = accepted,
                    EditPhase::Cancel => {
                        if let Some(before) = self.gestures.remove(&gesture) {
                            field.value = before;
                        }
                    }
                    EditPhase::Commit => {
                        self.gestures.remove(&gesture);
                        let after = accepted;
                        field.value = after;
                        if baseline != after {
                            self.undo.push(Edit {
                                index,
                                before: baseline,
                                after,
                            });
                            self.redo.clear();
                        }
                        self.publish(store);
                        return Some(WriteOutcome::Accepted {
                            canonical: UiValue::F64(after),
                            revision: store.revision(*path)?,
                        });
                    }
                }
            }
            _ => return None,
        }
        self.publish(store);
        None
    }
}
```

<!-- trial-file tests/drive.rs -->
```rust
#![forbid(unsafe_code)]

use std::{env, fs, path::Path};

use fret_core::{
    EditPhase, InputEvent, PointerButton, PointerId, PseudoState, UiAction, input::PointerPhase,
};
use fret_data::{DataStore, hot_reload::ReloadOutcome};
use fret_test::{FretTester, Role, Selector, SemanticAction, SurfaceState, TestError};
use proof_workbench::{
    Assets, Compare, RAMP, Result, SIZE, compiled, model::Document, node, options, ramp_file,
    settle,
};

const CASES: &[(&str, u8)] = &[("Exposure", 90), ("Contrast", 32), ("Lift", 96)];

struct Bench {
    ui: FretTester,
    doc: Document,
    compare: Compare,
    assets: Assets,
}

impl Bench {
    fn new() -> Result<Self> {
        let (assets, source) = Assets::load(Path::new("."))?;
        let mut store = DataStore::new();
        let doc = Document::new(&mut store);
        let mut ui = FretTester::mount_compiled(
            compiled(source)?,
            "Workbench",
            (SIZE.0 as f32, SIZE.1 as f32),
            store,
            options(),
        )?;
        let compare = ui.with_mount(|tree, _, _, mount| Compare::attach(tree, mount))??;
        compare.publish(&mut ui.tree, &doc);
        Ok(Self {
            ui,
            doc,
            compare,
            assets,
        })
    }

    fn take(&mut self) -> (Vec<EditPhase>, usize) {
        let actions = self.ui.take_output().actions;
        let receipts = settle(
            &mut self.doc,
            &self.compare,
            &mut self.ui.tree,
            &mut self.ui.store,
            &mut self.ui.base,
            &actions,
        );
        let phases = actions
            .iter()
            .filter_map(|action| match action {
                UiAction::SetPath { phase, .. } => Some(*phase),
                _ => None,
            })
            .collect();
        (phases, receipts)
    }

    fn button(&mut self, label: &str) -> Result<()> {
        self.ui.by_role(Role::Button, label).invoke()?;
        self.take();
        Ok(())
    }

    fn number(&mut self, label: &str) -> Result<f64> {
        Ok(self
            .ui
            .by_role(Role::SpinButton, label)
            .resolve()?
            .numeric_value
            .unwrap())
    }

    fn sample(&self, state: &SurfaceState) -> Result<u8> {
        let rect = self
            .ui
            .tree
            .visual_bounds(node(&self.ui.tree, self.ui.root(), "strip")?)
            .unwrap();
        let [gray, g, b, a] = state
            .frame
            .image
            .pixel((rect.x + 99.0) as u32, (rect.y + 17.0) as u32)
            .unwrap();
        assert_eq!([g, b, a], [gray, gray, 255]);
        Ok(gray)
    }

    fn pixel(&mut self) -> Result<u8> {
        let state = self.ui.get_surface_state()?;
        self.sample(&state)
    }

    fn event(&mut self, event: InputEvent) -> Result<Vec<EditPhase>> {
        let capture = self.ui.get_surface_state()?.capture_id;
        self.ui.dispatch_captured(capture, event)?;
        Ok(self.take().0)
    }

    fn reload(&mut self) -> Result<ReloadOutcome> {
        Ok(self.ui.with_mount(|tree, store, base, mount| {
            self.assets.reload(
                Path::new("."),
                RAMP,
                tree,
                store,
                base,
                mount,
                &mut self.compare,
            )
        })??)
    }
}

#[test]
fn drive_workbench() -> Result<()> {
    let field_count: usize = env::var("PROOF_FIELDS")?.parse()?;
    let mut bench = Bench::new()?;
    let first = bench.ui.get_surface_state()?;
    assert_eq!(first.frame.image.size(), [480, 346]);
    assert_eq!(first.epoch, first.capture_id.epoch());
    assert_eq!(first.tree.capture_id, first.capture_id);
    assert!(first.motion.settled);
    assert_eq!(bench.sample(&first)?, 64);
    assert_eq!(
        first
            .tree
            .elements
            .iter()
            .filter(|item| item.role == Role::SpinButton)
            .count(),
        field_count
    );

    for &(label, gray) in &CASES[..field_count] {
        bench.ui.by_role(Role::SpinButton, label).set_value(0.5)?;
        assert_eq!(bench.take(), (vec![EditPhase::Begin, EditPhase::Commit], 1));
        assert_eq!(
            (bench.number(label)?, bench.pixel()?, bench.doc.history()),
            (0.5, gray, (1, 0))
        );
        bench.button("Undo")?;
        assert_eq!(
            (bench.number(label)?, bench.pixel()?, bench.doc.history()),
            (0.0, 64, (0, 1))
        );
        bench.button("Redo")?;
        assert_eq!(
            (bench.number(label)?, bench.pixel()?, bench.doc.history()),
            (0.5, gray, (1, 0))
        );
        bench.button("Undo")?;
        println!("{label}: 0 -> 0.5 -> undo 0 -> redo 0.5, sample 64 -> {gray} -> 64 -> {gray}");
    }

    bench
        .ui
        .by_role(Role::SpinButton, "Exposure")
        .set_value(0.5)?;
    bench.take();
    let state = bench.ui.get_surface_state()?;
    state
        .frame
        .image
        .save_png(Path::new("artifacts/adjusted.png"))?;
    let toggle = Selector::by_role(Role::Switch, "Compare source");
    let element = state.tree.query(&toggle)?;
    assert!(!element.state.contains(PseudoState::CHECKED));
    bench
        .ui
        .perform(element.element_token, SemanticAction::Invoke)?;
    bench.take();
    assert!(matches!(
        bench.ui.input(state.capture_id).click(element.center()),
        Err(TestError::StaleCapture)
    ));
    let reference = bench.ui.get_surface_state()?;
    assert!(
        reference
            .tree
            .query(&toggle)?
            .state
            .contains(PseudoState::CHECKED)
    );
    assert_eq!(bench.sample(&reference)?, 64);
    assert_eq!(bench.doc.history(), (1, 0));
    reference
        .frame
        .image
        .save_png(Path::new("artifacts/reference.png"))?;
    bench
        .ui
        .input(reference.capture_id)
        .click(reference.tree.query(&toggle)?.center())?;
    bench.take();
    assert_eq!(bench.pixel()?, 90);
    println!(
        "Compare source: semantic invoke + coordinate click, checked and painted 90 -> 64 -> 90, stale reuse rejected"
    );

    let spin = bench.ui.by_role(Role::SpinButton, "Exposure").resolve()?;
    let [x, y] = [spin.bounds.x + spin.bounds.width + 26.0, spin.center()[1]];
    let mouse = PointerId::Mouse;
    let down = PointerPhase::Down(PointerButton::Primary);
    let up = PointerPhase::Up(PointerButton::Primary);
    let mut phases = bench.event(down.at(mouse, [x, y]))?;
    phases.extend(bench.event(PointerPhase::Move([14.0, 0.0]).at(mouse, [x + 14.0, y]))?);
    phases.extend(bench.event(PointerPhase::Move([12.0, 0.0]).at(mouse, [x + 26.0, y]))?);
    assert_eq!(bench.doc.history(), (1, 0));
    phases.extend(bench.event(up.at(mouse, [x + 26.0, y]))?);
    let after_drag = bench.number("Exposure")?;
    assert_eq!(
        phases,
        [
            EditPhase::Begin,
            EditPhase::Live,
            EditPhase::Live,
            EditPhase::Commit
        ]
    );
    assert!(after_drag > 0.5);
    assert_eq!(bench.doc.history(), (2, 0));
    bench.button("Undo")?;
    assert_eq!((bench.number("Exposure")?, bench.pixel()?), (0.5, 90));
    println!("Relative drag: {phases:?}, 0.50 -> {after_drag:.2}, one new undo restores 0.50");

    let before_cancel = bench.doc.history();
    bench.event(down.at(mouse, [x, y]))?;
    bench.event(PointerPhase::Move([14.0, 0.0]).at(mouse, [x + 14.0, y]))?;
    assert_eq!(
        bench.event(InputEvent::PointerCancel { id: mouse })?,
        [EditPhase::Cancel]
    );
    assert_eq!(
        (
            bench.number("Exposure")?,
            bench.pixel()?,
            bench.doc.history()
        ),
        (0.5, 90, before_cancel)
    );
    println!("Pointer cancel: restored 0.50 and left undo/redo depths at {before_cancel:?}");

    bench.ui.by_role(Role::SpinButton, "Exposure").focus()?;
    let focused = bench.ui.tree.focused().unwrap();
    let root = bench.ui.root();
    let compare = node(&bench.ui.tree, root, "compare-toggle")?;
    let file = ramp_file(Path::new("."))?;
    let original = fs::read_to_string(&file)?;
    let old = bench.ui.get_surface_state()?;
    let old_image = &old.frame.image;
    fs::write(&file, "@fret(1)\nexport template Ramp {\n")?;
    let bad = bench.reload();
    let rejected = bench.ui.get_surface_state()?;
    assert_eq!(bench.ui.tree.focused(), Some(focused));
    assert!(rejected.tree.elements.iter().any(|element| {
        element.value.as_deref() == Some("Proof ramp")
            || element.label.as_deref() == Some("Proof ramp")
    }));
    assert_eq!(bench.sample(&rejected)?, 90);
    fs::write(&file, original.replace("Proof ramp", "Live proof ramp"))?;
    let good = bench.reload();
    let live = bench.ui.get_surface_state()?;
    fs::write(&file, &original)?;
    assert!(bad.is_err());
    assert_eq!(good?, ReloadOutcome::Applied);
    assert!(
        live.tree
            .elements
            .iter()
            .any(
                |element| element.value.as_deref() == Some("Live proof ramp")
                    || element.label.as_deref() == Some("Live proof ramp")
            )
    );
    assert_eq!(
        (
            bench.ui.root(),
            bench.ui.tree.focused(),
            node(&bench.ui.tree, root, "compare-toggle")?
        ),
        (root, Some(focused), compare)
    );
    assert_ne!(old_image.bytes(), live.frame.image.bytes());
    assert_eq!(bench.sample(&live)?, 90);
    assert_eq!(
        (bench.number("Exposure")?, bench.doc.history()),
        (0.5, before_cancel)
    );
    live.frame
        .image
        .save_png(Path::new("artifacts/reloaded.png"))?;
    println!(
        "Imported save: invalid candidate rejected, repaired caption repainted in place, focus/model/history survived"
    );
    Ok(())
}
```

<!-- trial-file run_trial.py -->
```python
import difflib
import hashlib
import json
import os
from pathlib import Path
import subprocess

PACKAGE = '@proof/ramp'
ENTRY = f'{PACKAGE}/ramp.fret'
OUTPUT = Path('artifacts')
REGISTRY = Path('registry/ramp.fret')
LOCK = Path('fret-lock.json')
MODEL = Path('src/model.rs')
VIEW = Path('workbench.fret')
FRET = str(Path(os.environ['CARGO_TARGET_DIR']) / 'debug/fret')


def run(*args, code=0, log=None, **env):
    result = subprocess.run(args, env={**os.environ, **env}, text=True, capture_output=True)
    print(f'+ {" ".join(args)}  [exit {result.returncode}]', flush=True)
    if log:
        (OUTPUT / f'{log}.stdout').write_text(result.stdout)
        (OUTPUT / f'{log}.stderr').write_text(result.stderr)
    if result.returncode != code:
        raise RuntimeError(result.stdout + result.stderr)
    return result


def fret(*args, **kwargs):
    return run(FRET, *args, **kwargs)


def revise(version, source):
    REGISTRY.write_text(source)
    manifest = {'schema_version': 1, 'recipes': [{
        'id': PACKAGE, 'version': version, 'license': 'MIT', 'entry': REGISTRY.name,
        'files': [{'path': REGISTRY.name, 'uri': REGISTRY.name,
                   'sha256': hashlib.sha256(REGISTRY.read_bytes()).hexdigest()}],
    }]}
    REGISTRY.with_name('fret-registry.json').write_text(json.dumps(manifest) + '\n')


def active():
    return Path(json.loads(LOCK.read_bytes())['packages'][PACKAGE]) / REGISTRY.name


def image():
    paths = [LOCK, *Path('vendor').rglob('*'), *Path('.fret-upgrade').rglob('*')]
    return {str(path): None if path.is_dir() else path.read_bytes() for path in paths}


def upgrade(mode, *, status, code=0, log):
    source = () if mode == '--rollback' else ('--from', 'registry')
    report = json.loads(fret('upgrade', PACKAGE, mode, *source, '--format', 'json', code=code, log=log).stdout)
    assert report['status'] == status, report
    return report


def field_stage(count, name):
    output = run(
        'cargo', 'test', '--locked', '--offline', '--test', 'drive', '--', '--nocapture',
        log=f'drive-{name}', PROOF_FIELDS=str(count),
    )
    print(output.stdout.strip())


def add_field(label, scalar, rust_entry, rust_lines):
    inputs = (
        Path('Cargo.toml'), Path('Cargo.lock'), VIEW, REGISTRY,
        *sorted(Path('src').glob('*.rs')), *sorted(Path('tests').glob('*.rs')),
    )
    original = {file: file.read_text() for file in inputs}
    model = original[MODEL]
    start = model.index('const ADJUSTMENTS:')
    end = model.index('\n];', start)
    MODEL.write_text(model[:end] + f'\n    {rust_entry},' + model[end:])
    view = original[VIEW]
    view = view.replace('extern readonly samples:', f'extern {scalar}: Number = "proof.{scalar}"\nextern readonly samples:')
    view = view.replace('        row {\n            gap: 8px\n            proof_compare', f'        Adjustment &{scalar}(label: "{label}", setting <=> {scalar})\n        row {{\n            gap: 8px\n            proof_compare')
    VIEW.write_text(view)
    run('cargo', 'fmt', '--package', 'proof-workbench')
    run('cargo', 'fmt', '--package', 'proof-workbench', '--', '--check')
    fret('fmt', '--check', str(VIEW))
    changes = {}
    for file, old in original.items():
        diff = list(difflib.unified_diff(old.splitlines(), file.read_text().splitlines(), n=0))[2:]
        if not diff:
            continue
        changes[str(file)] = (sum(s.startswith('+') for s in diff), sum(s.startswith('-') for s in diff))
        print(f'{file}\n' + '\n'.join(diff))
    assert changes == {str(MODEL): (rust_lines, 0), str(VIEW): (2, 0)}, changes
    print(f'{label} touched {len(changes)} files and added {sum(row[0] for row in changes.values())} source lines')


def main():
    OUTPUT.mkdir(exist_ok=True)
    assert not LOCK.exists(), 'start with freshly extracted trial sources'
    base = REGISTRY.read_text()
    revise('1.0.0', base)
    installed = fret('add', PACKAGE, '--mode', 'import', '--dest', 'vendor', '--from', 'registry', log='add')
    assert json.loads(installed.stdout)['entry'] == ENTRY
    fret('fmt', '--check', str(VIEW), str(REGISTRY))
    drive = fret('drive', code=1, log='cli-drive')
    assert 'unknown command "drive"' in drive.stderr
    checked = fret('check', str(VIEW), '--entry', 'Workbench', '--deny-warnings', '--format', 'json', code=1, log='cli-check-app')
    diagnostics = json.loads(checked.stdout)
    assert [item['code'] for item in diagnostics] == ['E022_UNKNOWN_TAG']
    assert 'proof_compare' in diagnostics[0]['message']
    fret('check', ENTRY, '--entry', 'Ramp', '--deny-warnings', log='cli-check-ramp')

    run('cargo', 'build', '--offline')
    run('cargo', 'fmt', '--package', 'proof-workbench', '--', '--check')
    rendered = run('cargo', 'run', '--locked', '--offline', '--', str(OUTPUT / 'first.png'), log='first')
    print(rendered.stdout.strip())
    edited = run('cargo', 'run', '--locked', '--offline', '--', str(OUTPUT / 'first-edit.png'), 'Exposure=0.5', log='first-edit')
    assert '1 undo entries' in edited.stdout
    print(edited.stdout.strip())
    field_stage(1, 'exposure')
    add_field('Contrast', 'contrast', '("proof.contrast", |tone, value| (tone - 0.5) * (1.0 + value) + 0.5)', 3)
    field_stage(2, 'contrast')
    add_field('Lift', 'lift', '("proof.lift", |tone, value| tone + 0.25 * value)', 1)
    field_stage(3, 'lift')

    original = active()
    initial_lock = LOCK.read_bytes()
    local = base.replace('        width: 320px', '        // Match the width of the proof rail.\n        width: 332px')
    original.write_text(local)
    revise('2.0.0', base.replace('width: 320px', 'width: 312px'))
    before = image()
    conflict = upgrade('--apply', status='conflict', code=1, log='conflict')
    assert [item['kind'] for item in conflict['conflicts']] == ['edit_edit']
    assert before == image()

    upstream = base.replace('Proof ramp', 'Calibrated ramp').replace('height: 34px', 'height: 40px')
    merged = local.replace('Proof ramp', 'Calibrated ramp').replace('height: 34px', 'height: 40px')
    revise('2.0.0', upstream)
    original.write_text(local.replace('width: 332px', 'width: true'))
    before = image()
    failed = upgrade('--apply', status='failed', code=1, log='invalid')
    assert 'candidate validation failed' in failed['error'] and before == image()
    original.write_text(local)
    before = image()
    diff = json.loads(fret('diff', PACKAGE, '--from', 'registry', '--format', 'json', log='diff').stdout)
    assert diff['status'] == 'different' and image() == before
    plan = upgrade('--plan', status='planned', log='plan')
    assert plan['before']['version'] == '1.0.0'
    assert plan['upstream']['version'] == '2.0.0'
    assert plan['conflicts'] == [] and image() == before
    run('cargo', 'run', '--locked', '--offline', '--', str(OUTPUT / 'before-upgrade.png'), log='before-upgrade')
    applied = upgrade('--apply', status='applied', log='applied')
    assert applied['candidate_directory'] == plan['candidate_directory']
    assert active() != original and original.read_text() == local
    assert active().read_bytes() == merged.encode()
    fret('check', ENTRY, '--entry', 'Ramp', '--deny-warnings', log='cli-check-upgraded')
    run('cargo', 'run', '--locked', '--offline', '--', str(OUTPUT / 'upgraded.png'), log='upgraded')
    after = image()
    upgrade('--apply', status='no_op', log='again')
    assert after == image()

    upgrade('--rollback', status='rolled_back', log='rollback')
    assert LOCK.read_bytes() == initial_lock and active() == original and original.read_text() == local
    run('cargo', 'run', '--locked', '--offline', '--', str(OUTPUT / 'rolled-back.png'), log='rolled-back')
    before_png, after_png, back_png = ((OUTPUT / f'{name}.png').read_bytes() for name in ('before-upgrade', 'upgraded', 'rolled-back'))
    assert before_png == back_png and after_png != before_png
    for name, png in [('before', before_png), ('after', after_png), ('rollback', back_png)]:
        print(f'{name} PNG SHA-256 {hashlib.sha256(png).hexdigest()}')
    print('Upgrade: plan/conflict/validation/no-op were byte-stable; rollback restored active sources, lock and PNG')


if __name__ == '__main__':
    main()
```

</details>
