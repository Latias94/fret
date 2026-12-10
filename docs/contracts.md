# Core Contracts

These contracts describe the behavior visible to a host that compiles, verifies,
mounts, updates, and presents Fret UI. The source and package contracts follow
frozen `@fret(1)`. The compiler and loader APIs are available. The plan records
which mount and tooling paths have adopted those APIs.
[Language specification](fret-language-spec.md) | [Package and binary ABI](fret-pkg-abi-spec.md) | [Cutover plan](plans/23-fret-v1-cutover.md)

## Contract 1: `DrawList` & Hostless `wgpu` Rendering (`fret-render` + `fret-wgpu`)

1. **One paint ABI.** `DrawList` records ordered `DrawCmd` values of at most 64 B.
   `GpuClip` is 112 B, `QuadInstance` is at most 64 B, and `GlyphInstance` is at
   most 48 B. Frame-local side tables store transforms, materials, and decoration.
   `DrawList::clear` preserves capacity. `DrawList::decoration` borrows contiguous
   shadow and gradient-stop storage. Repeated extraction of unchanged decorated
   geometry allocates zero bytes after warmup. `BorderWidths` describes logical
   quad borders and `NineSliceInsets` describes sprite insets.
2. **Indexed paint.** Quad instances carry 32-bit brush and nine-slice indices.
   `PaintPayloadBuffer` resolves immutable templates by `(TemplateId, ThemeContextId)`
   into `GpuGradientPayload` (176 B) and `GpuBgImagePayload` (48 B). `fret-wgpu`
   binds the records as a read-only SSBO and gates uploads on payload changes.
   `fret-cpu` reads equivalent indexed records from the same list. The context key
   separates simultaneous themes. A gradient of two to eight stops fits in the
   quad's draw without an offscreen pass. Color interpolation and compositing use
   finite premultiplied linear RGBA. [Paint storage ABI](fret-pkg-abi-spec.md#34-cpu-rom-templates-0x07-vs-per-frame-multi-theme-gpu-paintpayloadbuffer-ssbo)
3. **Surface coordinates.** `fret_render::SurfaceMapping` maps logical pixels
   (`(0, 0)` at top left) to the physical content rectangle. `UiScalePolicy`
   resolves the mapping and `ViewportMetrics::from(mapping)` takes its layout
   projection. World-space `raster_scale` independently sets text raster density.
   `Color` stores linear RGBA with explicit `from_srgb8`, `from_srgb`, and
   `from_linear` constructors. `with_hdr_calibration` sets linear units per SDR
   white and the peak relative to that white (both default to `1.0`).
   `UiPassState::set_surface_calibration` updates that calibration without
   invalidating geometry. An `Rgba16Float` target anchors ordinary UI white to
   the host paper white and uses headroom for highlights. Texture and backdrop
   output use a soft highlight shoulder. Blur uses Karis suppression above SDR
   white and Gaussian weights below it. The host configures presentation and
   output color space. [HDR integration](engine-integration.md#hdr-calibration-and-frame-costs)
4. **Extract, prepare, record.** `WgpuUiRenderer` shares pipelines, textures,
   materials, and public glyph atlas pages on a device. Pipeline keys include
   SDR/HDR formats, MSAA, and standard or Reverse-Z depth comparison. `UiPassState`
   owns per-surface instances, overlap-aware batching, and frame transforms.
   Prepare reuse checks draw list identity and revision, font scope, logical size
   and scale, 2D/3D mode, pass target, and resource revisions. A reuse hit skips
   geometry collection and instance and atlas uploads. The caller owns device
   error callbacks. `DrawList: Send` permits
   double-buffering extraction and prepare with an available `FontResolver`.
   - Wrap the caller pass with `UiRenderPass::new(&mut pass, attachment_size)`.
     Supply its actual physical extent and use `with_scissor` for a narrower host
     scissor. Use `render_screen` for overlays or offscreen surfaces and
     `render_with_projection` for world panels. The camera, world model, pixels per
     unit, gamma, HDR scale, and glyph display transfer policy update uniforms.
     Re-extract text when its world-space raster scale changes.
   - Record visible world panels whenever the caller redraws the 3D attachment.
     Prepared instances replay against the caller's color and depth. Reverse-Z
     uses a `Depth32Float` clear to `0.0` and a `GreaterEqual` pass target.
     A post-upscaler pass uses depth at the output extent.
     [World-space pass recipes](engine-integration.md#reverse-z-and-post-upscaler-world-panels)
5. **Text and icons.** `TextLayoutCache` supplies glyph IDs through `FontResolver`.
   The shared atlas namespaces those IDs by `FontScope`. Manual lists can share
   an explicit namespace from `next_font_namespace()`. Re-extract or advance
   manual revisions after changing the font database. Prepared and recorded
   instances pin pages until their last GPU submission releases them.
   `clear_glyph_atlas()` invalidates the next glyph-bearing prepare. Reprepare
   deferred rasters until the visible set is resident and use `prewarm_glyphs`
   during loading. The atlas reports `deferred_glyph_rasters` and `glyph_evictions`.
   `GlyphRunSource::PrivateText` uses separately bounded residency and telemetry.
   Small upright text uses coverage masks keyed by hint mode and subpixel
   position. Color glyphs use `Rgba8UnormSrgb`, and transformed or large outlines
   use distance fields with derivative-based antialiasing. `NodeKind::Icon` fits
   a vector path into its content rect, snaps its bounds, pads stroke masks, and
   tints through `color`. `DrawList::push_icon` records a `GlyphRun`. Reusing the
   immutable icon shares its alpha mask at a given physical raster size. An
   accessible name gives a plain icon image semantics.
6. **External textures and materials.** Register
   `ExternalTextureDesc { view, transfer, alpha, sampler, owner }` under a
   `TextureId`. Premultiply filtered sprites in linear light before encoding
   sRGB. Already-premultiplied engine textures remain zero-copy. The recorded
   pass holds the `owner` lease through GPU completion. Replacing a view,
   sampler, or lease with matching alpha and transfer modes preserves prepared
   instances. Mode changes and removal invalidate the states using that texture.
   Use `Repeat` and out-of-range UVs for tiling. `NineSliceInsets::inset_scale`
   converts texel insets to logical border widths and defaults to `1`.
   - Update dynamic textures before submitting dependent draws and call
     `WgpuUiRenderer::mark_texture_updated` to refresh cached layer and backdrop
     content. Clear transparent targets to `(0, 0, 0, 0)` and write premultiplied
     RGB in the attachment's blending color space.
   - A registered `CustomMaterial` uses `material_layout()` for group 0 with
     dynamic globals, 64 B instance payloads, and clips. The material owns groups
     1–3. `set_material_bind_group` preserves prepared instances. A pipeline
     replacement or removal invalidates draws using that registration.
     `vertex_count == 4` enables instanced quads. Other counts draw in order for
     vertex-pulled geometry.
   - Sprite and nine-slice sampling preserve stretch, tile, and tile-fit
     behavior. Tiling clips the last repetition and tile-fit fits a whole number
     of repetitions. A radial sweep starts at the top at zero angle and grows
     clockwise for positive angles. CPU alpha hit testing uses the same mask.
7. **Clipping and compositing.** Outer rects and border widths snap under one
   surface rule, then inset to the padding-box radii shared by GPU, CPU, hit
   testing, and editors. Open-axis clip flags and elliptical insets fit in
   `GpuClip`. Custom materials apply `fret_clip_coverage` to premultiplied output.
   Rectangular hardware scissors, per-instance rounded clips, and simple
   per-node opacity preserve batching. `QuadDecoration` orders outer shadows
   behind the quad and inset shadows inside the padding contour. Zero blur uses
   analytical coverage. `BackgroundClip::BorderBox` places the border over the
   fill. `PaddingBox` partitions fill and solid border. Supply unfaded colors so
   `SdfQuad.opacity` applies the fade once.
   - Group fades with overlapping paint, explicit isolation, and non-default
     blend modes use isolated layer scopes. `prepare_layers` records cropped
     intermediates. Use `WgpuUiRenderer::isolated_layer_target()` for materials
     within a layer. Non-`SrcOver` scopes composite over the scene after rendering
     their contents. Filters apply in order to straight linear RGBA before
     re-premultiplication. Backdrop saturation adjusts the existing blur result.
   - Screen and offscreen blur sample prior paint or the host's resolved
     `BackdropSource::Copy`. Prefix replay uses a depthless 1× target and skips
     inline slots. An inline `RenderSlot` records in the root pass. An isolated
     layer containing a slot returns `RenderError::RenderSlotInIsolatedLayer`.
     To blur slot content, resolve it to a scene texture before the foreground
     pass. Supply an offscreen texture for blur behind a world panel. Zero blur
     encodes zero blur passes and captures.
   - `prepare_layers_cached` admits a single depthless, top-level `SrcOver` layer
     of built-in quads after a full prepare hit. Layers with filters, scene
     inputs, textures, materials, or slots follow regular preparation. Confirm
     the encoded work with `LayerPrepass::submitted` after enqueueing it. An
     unconfirmed attachment requires re-recording. `last_stats` reports encoded
     prepasses, filter counts, copied bytes, and peak offscreen attachment bytes.
     [Measured cache admission](adr/0023-measured-cache-admission.md)

[Shared paint ADR](adr/0021-shared-drawlist.md) | [Caller-owned GPU pass ADR](adr/0022-caller-owned-gpu-pass.md)

## Contract 2: `@fret(1)` Source, Compiled Assets and Reactive State

### Source and bundle admission

1. **Source.** `fret-syntax` selects the grammar from the first non-trivia line
   `@fret(1)` and retains original bytes and spans in a lossless CST. Unknown
   revisions support indexing and saving. `fret-compiler` enforces the exact
   lowercase `fret.toml` and `fret.lock` filenames. It resolves dependencies from
   manifest constraints and available candidates, links imports through
   `[exports]`, and validates types, bindings, skins, language and control
   contracts, and manifest lints. The frozen Package and Binary ABI
   specification defines lockfile-pinned selection.
   Libraries link statically. Apps and Mods produce deterministic ABI v1 `.fretb`
   bundles, and a Mod can pack assets in a flat `.fretpak`.
2. **Binary verification.** `fret-loader` enforces `#![forbid(unsafe_code)]` and
   accepts supplied bytes, binding expectations, and profile limits.
   `verify_fretb_envelope` checks the 64 B header, ascending section directory,
   16 B alignment, zero padding, domain-separated BLAKE3-128 digest, and
   signature policy. `verify_fretpak_envelope` checks the 48 B header, ordered
   directory and its digest, 16 B zero-gap alignment, and the payload digest
   of entry 0 (`mod.fretb`). Full archive admission checks the asset payload
   digests in `entries[1..]`. Mount admission uses
   `AssetProvider::probe_decoded_gpu_bytes` to enforce decoded VRAM budgets.
   Section verification independently checks `TypeTable` structure and taint,
   `FlatExprDag` exact types and live registers, and resource minima.
   Admission precedes publication of bindings, routes, and runtime state by
   `fret-data`.
3. **Authority and cost.** Restricted mounts require explicit grants for host
   paths, actions, tags, assets, and schemes. Path and action grants match
   dot-delimited namespaces. Asset grants match slash-delimited canonical paths,
   with separate scheme grants. Check the candidate and reserve
   physical GPU resources including retained exits before publication. The
   restricted GPU path uses `create_sandbox_pass_state(SandboxRenderQuota)` to
   bound pixels, offscreen and filter work, glyph rasters, and atlas evictions.
   A Mod receives the narrower `@mod override` capability envelope and a finite
   `MountProfile`. Independently derived minima and cumulative limits guard load.
   The frame-boundary `ModRuntimeLedger` guards live amplification. A rejected
   candidate preserves the live mount, routes, and reservations. Host revocations
   still retire the leases they govern.
4. **Evolution.** `HostSchemaHash` pins externs, actions, controller wraps,
   material layouts, and entry ports. `PresentationHash` identifies the
   presentation revision for reload. `fret_compiler::diff_app_abi` compares public
   parts, capability masks, token and discrete-enum ABIs, and host schema hashes.
   A stale part is skipped locally (`W601`). A narrowed capability (`W602`),
   incompatible token (`E612`), target mismatch (`E609`), or quota breach (`W603`)
   rejects the Mod or schedules frame-boundary quarantine according to the ABI.
   The 12-pool relocation watermark rolls back failed Mod attachment.

[Source ADR](adr/0003-fret-source-model.md) | [Restricted mount ADR](adr/0010-restricted-mounts.md) | [Mod admission and evolution](fret-pkg-abi-spec.md#4-zero-trust-mod-mount-admission-mountprofile-frame-boundary-ledger-and-evolution-matrix)

### Composition, style, and layout

- `component` declares typed inputs, outputs, events and slots. Filled content
  keeps its caller's lexical context. `...root: Props<...>` grants named
  capabilities and is spread once on the single root node. `as export part
  name: Skin<...>` exposes a typed visual endpoint. A forwarded part's capability
  set is a subset of the original. `override part` and `@mod override` use those
  explicit grants.
- Pure-static `skin` resolves discrete parameters, token slots, and bounded
  `when` predicates. A pseudo-state predicate checks one node in `O(1)`.
  `@visual_from(&handle, .hover)` explicitly supplies a read-only state to the
  target. The atomic-slot precedence is primitive defaults, resting values,
  dynamic responses, and authorized external overrides. The winning declaration
  owns the property and its dependency edges. Controller write routes come from
  typed channel bindings.
- `@theme` applies typed token tables in lexical scope. In a list of themes the
  last applicable table for a schema wins. `ThemeScopePool` keeps scope state at
  `0 B/node` overhead. A paint switch replaces the scope context and refreshes
  its dynamic paint readers. Metrics and layout changes walk only marked lexical
  branches. Projected slots retain the caller's scope. Portals retain lexical
  theme, direction, and context while resetting typography to the scope baseline.
- `fret-core` encapsulates Taffy. Host APIs use `fret_core::Direction` and Fret's
  retained layout types. The six v1 topologies use a single `Size` slot per axis.
  `.contents` preserves lexical ownership while splicing flow children into the
  effective layout parent. `@container`, `split_scope`, and `@portal` have bounded
  layout proofs. `dp` scales with density and `rem` also follows accessibility
  text scaling. The 64-bit 10,000-node heap limits are 8,350,000 B before layout
  and 8,600,000 B after layout. The v1 SoA and scope-pool addition stays within
  200 KiB. Warmed no-op frames and steady-state update paths reuse storage.

[Skin ADR](adr/0004-single-node-cascade.md) | [Theme ADR](adr/0007-lexical-themes.md) | [Layout ADR](adr/0015-incremental-layout.md)

### Bindings, actions, and privacy

- Shared typed `extern` values live in `DataStore`. Instance-local state stays
  with its owning instance. `DataStore::flush` settles shared computed paths and
  drains bindings for the target tree. A mount flush settles its own bindings.
  Changed paths notify their readers and equality cuts off propagation. Mounts
  retain extern type and write contracts while live. Each mount verifies its
  tree and store. Unmount releases local state and subscriptions.
  `DataStore::remove_tree` releases the tree's mounts.
- A one-way `:` binding supplies a value. `inout!` requires `<=>` and a writable
  place. `<=>?` forwards channel presence and any available writer. A supplied
  null can retain a writer. Omission can select a local backing slot or fall
  through a relay. `using .change | .blur | .enter` spells the available policies.
  Validate event effects as a batch. Evaluate operations in order against
  staged values, then publish successful local changes and ordered host intents
  together. `set` updates local state and `write_intent` proposes an edit. The
  host settles domain writes and Undo. A vector-channel write merges the edited
  channel into the latest accepted parent value. Bindgen preserves the declared
  action shape, including absent payloads, explicit nullable values, named
  fields, and lossless `u64`.
- An outer `Secret<T>` keeps data and discriminants private. Public control flow,
  keys, geometry, action occurrence, and public writes accept public inputs. A
  `ContainsSecret(τ)` struct, enum, or list retains public outer structure and
  tainted secret projections. Branchless computation retains taint. For example,
  a comparison of a secret with a public value yields `Secret<Bool>`. Source
  validation and binary verification check the applicable taint rules independently.
- Secret text and wrapped inputs require proven extrinsic width and constant
  height, with explicit extrinsic height for multiline content. Clipping on both
  axes, fixed baseline and overflow metrics, and masked accessibility and
  telemetry keep secret content from controlling public observations. Public
  snapshots include public initialized source values. Hydration applies
  compatible values through normal dirty notifications. Mount the same named
  scope before hydrating its local values.
- A typed `PatchOp` pins a physical source declaration and expected baseline.
  Preview validates affected candidates and reports changes to values, routes,
  privacy, and sessions. Publication rechecks the baseline and writable scope
  before installing the approved files with atomic per-file replacement. On
  failure it performs best-effort rollback of files already installed and
  reports any rollback errors alongside the publication error. [Tooling ADR](adr/0024-validated-tooling.md)

[Reactive-state ADR](adr/0006-reactive-state.md) | [Host-settled edits](adr/0011-host-settled-edits.md) | [Language specification](fret-language-spec.md)

### Hostless seams, retained mounts, and virtualization

- The host injects localization, locale revision, document direction, and font
  fallback. The compiler checks each `t(...)` against the pinned scalar and inline
  signatures. Resolution discards a failed locale's partial output before trying
  the next admitted locale. `rich_text` places inline boxes in translation order
  and exposes their alternatives at the corresponding accessible positions.
  [Localization ADR](adr/0008-injected-localization.md)
- The host injects assets through `AssetProvider`. It registers ready textures
  before publishing them with `DataStore::set_texture_resolution`. Pending and
  failed results can use a fallback or omit the texture draw. `ResourceMap`
  supplies atlas and slice metadata, and `set_render_target_resolution` binds
  host-registered render targets. Composite providers fetch, revise, and release
  assets through the same owner. LiveOps updates validate bytes before
  publishing revisions and removals together. [Asset ADR](adr/0009-asset-resolution.md)
- A mount owns its authored children and bound properties. Hosts set bound values
  through `DataStore` and attach Rust-owned children through a trusted `host_slot`
  or registered extension container. `MountedBlueprint::host_slot` looks up
  the attachment by its authored key. A surviving attachment retains its Rust
  children in order. A retired attachment retires the attached subtree.
- Reconcile validated assets in place. The `Survivor Map` matches explicit handles
  by component instance, loop-key stack, and handle symbol, and anonymous stateful
  sites by owner, loop-key stack, static lexical call-site ordinal, and callee or
  tag. Check focus, drafts, IME, captures, and tracks for compatibility before
  transferring them. `PatchImpactReport` describes affected resources. Consumers
  that opt into `MountDelta` reset `sessions_reset` before rebinding and release
  `removed` instances. [Reload ADR](adr/0005-keyed-reconciliation.md)
- `VirtualRowPool` reuses retained slots around a bounded visible window. Adapter
  keys identify items and surviving keys retain their state. `for item in
  @virtual(adapter, ...)` reads a host-injected `VirtualAdapter<T>` under a bounded
  viewport. The viewport and loop share the adapter revision. Include pinned,
  visible, and overscan occupants in capacity. A reused slot retires its prior
  routes and semantic IDs. Capture a `SlotToken` for deferred work and validate it
  immediately before delivery. Two-dimensional grids retain the
  `(row_key, col_key)` pair. [Virtualization ADR](adr/0014-keyed-virtualization.md)

### Headless Controller Authoring

`ControlSpec` and `CONTROL_TAGS` publish built-in contracts for `BaseRuntime`.
`wraps headless::Control` binds a component to its controller and semantic parts.
Custom controllers use their registered descriptors. One primary owns activation,
focus, role, and geometry. Decorators claim or observe admitted secondary routes,
with at most one claimant per exclusive route and live generation.
`MountedParts` consumes mount deltas and `ControlProjector` applies `Projection`
to the owner. `ControlReadView` and `StepOutput` describe a transition with
`EffectOp`s and an optional `EditProposal`. `ControlledPort` settles receipts by
edit key and current revision. `ValidationKey` identifies the current field
validation request and value generation.

`UiSchema` and `UiReflect` supply reflected field metadata. `UiReflect::try_set_field`
applies a write or returns `FieldRejection` with the object intact. The inspector
reports `Consensus<T>` independently from edit eligibility. `InspectorController`
groups `Begin`, `Live`, `Commit`, and `Cancel` by gesture and submits stable target
IDs to a host `TransactionSink`. The sink applies an edit atomically and returns
canonical values, or returns a `WriteRejection` that preserves the draft.
`EditHistory::recording` records accepted, nonempty edits. [Edit settlement ADR](adr/0011-host-settled-edits.md) | [Headless controls ADR](adr/0012-skin-agnostic-controls.md)

## Contract 3: Unified Input, Cues, Semantics & Dock Host (`fret-core`, `fret-a11y`, `fret-host`)

### Input, IME, and cues

- Each surface supplies a logical extent, physical content rectangle, safe
  insets, and invertible mapping. Root sizing modes include `Surface`, `Pane`,
  `IntrinsicCrossFill`, and `Intrinsic { max }`. Presses in letterbox bars pass to
  the scene. Resolve a fresh press against the HUD, eligible 3D panels, and scene
  occlusion, then hold its owner through release or cancellation. Active 3D
  captures project onto the panel plane. `WorldPointerRouter::pointer_verdict`
  reads sequence ownership and passive hover in constant time.
- `UiTree::dispatch` routes pointer, keyboard, gamepad, and IME input under
  `DispatchOptions` and returns `InputResponse`. `NodeEligibility` applies reachability,
  modal, focus, and read-only rules. `AlphaMaskHitFilter` admits opaque sprite points
  for screen and ray hits. `capture_edit_pointer` ties capture and pointer-lock
  lifetime to edit eligibility. Read-only text retains selection and copy.
- A container with `overscroll: .contain` stops chaining at the edge of an axis
  with positive scroll range. Zero-overflow axes pass the delta along the hit
  path. `RoutingTrace` exposes the decision and responsible node on demand.
- One snapped text origin drives glyphs, caret, selection, hits, baseline, and
  IME positioning. `ime_query` supplies current geometry. The Wayland surrounding
  text bridge uses a bounded UTF-8 excerpt and checks editor identity, session,
  document revision, and edit boundaries before applying deletion. The editor
  owns preedit. Password masking protects display and the `Secret<T>` binding
  protects data. A granted one-shot submit receipt revalidates the current draft
  and privacy generation before consumption. The receipt allows the authorized
  host to retrieve the value after the submit intent arrives.
- Navigation, activation, cancellation, and edits carry their `SeatId`. Edits
  also carry `SurfaceId` and `TransactionId`. Each seat owns its focus, gamepad
  engagement, active input device, and glyph family. The host supplies
  primary shortcut modifiers. `@focus(...)` sets neighbors and fallback policy.
  `keymap` and `@shortcut` declare scoped routes. Choreography advances on the
  host clock. Set `UiTree::set_cue_capacity` and drain `UiTree::drain_cues()` to
  read seat-tagged cue feedback.

[Input routing ADR](adr/0018-unified-input-routing.md) | [Text editing ADR](adr/0016-retained-text-editing.md) | [Motion ADR](adr/0020-data-driven-motion.md)

### Presence and semantic projection

- Conditional branches and overlays settle closure before payload flush. A
  bounded exit snapshot retains last-frame paint and its resources. Input, focus,
  commands, and semantics retire at close. Reopening can resume from the current
  sample and invalidates the retiring `transition_epoch`. Placement supplies the
  animation pivot. `@portal` and `@anchor_to` place overlays in the declared host
  plane, including panel clipping and modality where configured.
- `DismissAttempt` requests modal closure on Escape or primary scrim press.
  Closure begins only on acceptance, and the modal consumes the initiating
  gesture through release. Outside light dismissal can close a linked menu group
  and forward the initiating press when configured. Tooltip timing uses host time
  and warm-group grace. World panel portals remain within their owner. The host
  can project scene occlusion through `WorldUiPanel::project_occlusion`.
- `HostCommand::OpenPopup` presents a distinct admitted `SurfaceId` with native
  global positioning and tracks its owner and anchor. `HostCommand::ClosePopup`
  retires it. Use in-tree popups on platforms without global positioning.
- `SemanticsNode` supplies one projection for AccessKit, observers, and tests.
  Relation accessors expose ordered, deduplicated label and description targets
  and remove them on retirement. `A11yCursor` reads incremental geometry,
  semantic, and removal updates. Moving or scrolling a published container reuses
  descendant state and text runs. Recycled slots rotate external `AccessId`s. Idle windows coalesce semantic-only
  flushes before swapchain acquisition with zero GPU submissions. `show(None)`
  publishes an empty window root. `UiObserver`, `UiSnapshot`, and `FrameStats`
  expose opt-in observations.
- Toggle buttons expose explicit `pressed` state, editable comboboxes route string
  actions through the editor, and numeric controls can expose a spoken value
  alongside the range. Tables expose retained column counts. Urgent toasts use
  an assertive live region independent of visual admission. `a11y: .decorative`
  hides visual chrome from semantics and focus while preserving paint.
  `HostApp::handle_semantic_action` gets first claim on validated activation,
  numeric edits, expansion, and collapse. Returning `false` delegates to the
  built-in controller. `ShowContextMenu` resolves the eligible context target.
  Text edits route to the core editor and notify the controlling component.

[Presence ADR](adr/0013-retained-lifecycle.md) | [Semantic projection ADR](adr/0017-semantic-projection.md)

### Scoped commands

`CommandContext` captures a route on one tree, surface, and seat. Layers inherit
their opening context. A sparse slot resolves from the nearest unmasked provider.
Host `ContextFallback` layers resolve missing values in priority order and revoke
their snapshots on update or retirement. Supply `with_origin` and a host-owned
`with_owner` lease for a foreign tree. All non-shared resolved values must agree
with the route's `ContextDomain`. `CommandRegistry::set_context_validator` checks
application handle generations and consistency.

Use `evaluate_command` for ordinary command surfaces and `evaluate_overlay_command`
for a selection that closes a layer. Obtain display context from
`layer_command_context` and execute with the selection event's snapshot and the
same explicit arguments. Execution checks liveness, authorization, and eligibility
before closure, focus restoration, or action delivery. Check both the target
and the captured focus after closure. The host owns `UndoPolicy`. Chords retain
first-stroke scope. A disabled match consumes the shortcut and hover-first
routing preserves keyboard focus. [Scoped commands ADR](adr/0019-scoped-commands.md)

### Docking and native presentation

- `dockspace::host::LogicalHost` owns splits, tabs, and contained floats.
  The host supplies geometry, pointer clearance, and time. Redraw after
  `paint_display_list_with` returns `Deferred` and settle each ready token with
  `finish_presentation` as `Presented` or `Dropped`. Only a presented frame
  changes visible placement, pane input, and window semantics. Composition retains
  pane draw resources and clips in dockspace order. CPU damage includes the old
  and new bounds of moved panes.
- A same-item layout change retains the tree, scroll, drafts, and preedit and
  translates the IME caret into window coordinates. Changing the editing target
  ends the old session first. `active_document_context` follows committed focus
  and Document/Utility roles. Escape cancels a captured dock drag and consumes
  its matching release. `FloatPane` requests a contained float and `CloseTab`
  requests an app-approved close. Persist dockspace documents with stable
  external item keys.
- `DragPayload` carries item handles and `Move`, `Copy`, or `Link` effects. For a
  host-handled drop, capture a receiving-tree receipt with
  `capture_drop_destination` and pass it to `DragSession::complete`. Check a
  deferred `DropDestination` before delivery. Retired destinations cancel the
  drag. A cross-window drop arrives with `source == None`. `ExternalDropHandoff`
  carries a lease to an external 3D destination. Dropped or revoked handoffs
  settle as cancellations. A `DropTarget` admitting `DragKindId::EXTERNAL_FILES`
  receives one `UiAction::ExternalFileDrop` with the target and ordered paths.
- `HostSession::with_gpu` accepts the engine's WGPU resources, requirements, and
  `DeviceErrorState`. The engine forwards errors and device loss. After loss,
  `HostApp::recover_shared_gpu` supplies a matching replacement and fresh observer.
  The host creates a replacement for a host-owned GPU. `HostApp::on_gpu_recovered`
  rebuilds application resources after device-scoped state and surfaces reset.
- The host syncs window and titlebar theme, zoom, platform preferences, and
  locale before resolving bindings. An explicit theme update survives a native
  query that offers no theme. `HostApp::environment` can override preferences
  per surface. `HostApp::on_actions` borrows `ClipboardService`. Its
  `read_preferred` negotiates representations in caller order. Text truncates
  at complete grapheme boundaries. HTML, RGBA8 images, and custom bytes must
  fit intact. Native backends can materialize the representation before the
  return-size check. Automatic input and primary-selection pastes are limited
  to 1 MiB. Closing a window and exiting the session use distinct `CloseReason`s.
  Session exit asks each admitted window before retiring its surface.
- `PaintOverlay` and `CursorResolver` are borrowed for their calls. The paint
  callback runs in the widget's transform and ancestor clip. Cursor resolution
  uses the eligible hit route, including after stationary-pointer reconciliation.
  `request_anim_frame` wakes the next frame from input and is consumed after
  presentation when issued during a frame. Renew the request for ongoing work.
- Label reveal counts extended grapheme clusters. After-shaping reveal keeps
  full layout and masks paint. Before-shaping reveal measures the visible
  prefix. Per-glyph effects use the host clock and settle under reduced motion.
  Editors count maximum length in Unicode scalar values, with UTF-8 and UTF-16
  offsets for editing and IME.
- WebViews, video, maps, and external 3D composite through offscreen `TextureId`,
  `render_slot`, or `Viewport` surfaces. Fret owns their shared clip, transform,
  hit testing, and z-order. Independent native windows and popups retain their
  host-owned lifecycle. [Hostless runtime ADR](adr/0001-hostless-runtime.md)

### Tree and surface ownership

- The docked primary window composites the visible `HostedSurface`s of one logical
  dockspace. Each independent window or native popup presents its own active
  surface. Floating panes remain in the primary container.
- Each `UiTree` owns one `LayoutState` with one logical geometry per `NodeId`.
  Multiple projections of that layout can share prepared geometry. Simultaneous
  interactive views with different layouts of the same HUD use independent trees
  and can share `DataStore` values.
- Advance motion once per tree per frame. `SurfaceFrame::finish` takes a tree-level
  tick on each call. For multiple presenting roots in one tree, tick once and
  lay out and extract additional roots directly. [Hostless runtime ADR](adr/0001-hostless-runtime.md)
