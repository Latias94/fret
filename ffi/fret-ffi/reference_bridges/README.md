# Reference render bridges

The four C++20 sketches take a successful `FretRenderPacket` and engine-neutral host hooks declared in [bridges.hpp](bridges.hpp). They share the [C99 recorder](replay.c) for range and lifetime checks, globals, and in-pass slot and material dispatch. Compile the recorder as C99 and link it with the selected C++ sketch. The host maps the hooks to engine calls and owns GPU resources through submission completion. Discard the recording if any hook fails. [Shader bindings and execution rules](../shaders/README.md)

## Raw Vulkan

`raw_vulkan` supplies each shelf's buffer-relative offset and row length in texels, then declares the texture accesses before each copy or graphics pass. Use a four-byte-aligned staging base and implement `copy_shelf` with `vkCmdCopyBufferToImage`. Set `bufferImageHeight` to zero and take `imageOffset` and `imageExtent` from the shelf. In `barriers`, map `FRET_USAGE_COPY_SRC`, `FRET_USAGE_COPY_DST`, `FRET_USAGE_ATTACHMENT`, and `FRET_USAGE_SAMPLED` to transfer source, transfer destination, color attachment, and shader read access and layouts. [raw_vulkan.cpp](raw_vulkan.cpp)

Map the recorder's copy hook to `vkCmdCopyImage` and its graphics hooks to `vkCmdBeginRendering` and `vkCmdEndRendering`. The draw hook binds the supplied globals and resources and calls `vkCmdDraw(4, cmd.instances.count, 0, 0)`. Keep depth/stencil attachment state across root passes when slots need it.

Use positive viewport height, separate sampled image and sampler descriptors, and a storage buffer at set 0 binding 1. Resolve multisampled scene color into a copy-capable single-sample root before a packet requesting capture. A host can use physical aliasing for compatible transient images with disjoint inclusive intervals and explicit aliasing barriers. Keep descriptors, resources, and buffer slices alive through GPU completion.

## Unreal Render Dependency Graph and direct D3D12

`unreal_rdg` copies the CPU snapshot and declares graph nodes during Setup. Register the host's resolved scene color and external textures and construct one `FRDGTextureRef` per transient. The copy node declares its source and destination for `AddCopyTexturePass`. Graphics parameter structs declare the attachments and every sampled texture before execution. Attach root depth when slots need it. Declare slot and custom-material resources during Setup. Invoke each graph node's `execute` with its live command recorder. When RDG manages raster scope itself, map the begin and end hooks to the state setup required inside its raster lambda. [unreal_rdg.cpp](unreal_rdg.cpp)

For a direct D3D12 recorder, use `D3D12_TEXTURE_COPY_LOCATION` with a placed footprint for each shelf. Its offset includes the 512-byte-aligned upload base. Set width, height, format, and the exact 256-byte-aligned row pitch. Each packet `COPY_RECT` issues `CopyTextureRegion` between textures with resources in `COPY_SOURCE` and `COPY_DEST`, after ending the active render pass. Reopen root graphics with load semantics. Keep one instance SRV. Follow the shader binding table for the sampler index SRV and sampler descriptor table. Pipeline and root-signature objects are owned by the host.

## Godot RenderingDevice

`godot_rd` allocates atlas pages and transients through host hooks, assembles each tightly packed atlas page from its shelves, and uploads the pages before recording draw lists. Map `texture_update` to `RenderingDevice.texture_update` with the assembled bytes. Create an `RDShaderSPIRV` by using per-stage SPIR-V from the same shader module or a native backend that accepts the packaged multi-entry SPIR-V. Keep separate image and sampler bindings where required by the chosen shader interface. [godot_rd.cpp](godot_rd.cpp)

For each graphics pass, bind the framebuffer for its target. Use clear or keep according to `load`, record commands in order, and store the attachment. A slot records compatible 3D pipeline draws in that active list. Hosts that lack inline recording can supply the 3D content as a pre-rendered external texture through a different DrawList. Finish the draw list before `texture_copy` and pass explicit copy origins and extents. Keep rendering work on Godot's permitted render thread. RenderingDevice revisions with combined image/sampler bindings or limited render pass state need a shader binding adapter or the native Vulkan recorder.

## Unity render graph

`unity_native` copies the FFI ranges before enqueuing an event. On the render thread the event builds the graph against live camera and external resources, with one raster node per graphics pass and one transfer node per explicit copy. Declare every primary and secondary texture read along with the color attachment. Bind the supplied globals and scissor and issue a procedural triangle-strip draw using the packet instance count. Use the native plug-in event to record bindings or slot work that the managed API cannot express. The host restores graphics state after a custom material or slot and maintains color and depth load semantics between nodes. [unity_native.cpp](unity_native.cpp)
