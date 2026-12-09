#ifndef FRET_REFERENCE_BRIDGES_HPP_INCLUDED
#define FRET_REFERENCE_BRIDGES_HPP_INCLUDED

#include "replay.h"

#include <algorithm>
#include <array>
#include <functional>
#include <memory>
#include <span>
#include <unordered_set>
#include <utility>
#include <vector>

namespace fret::reference {

struct AtlasPage {
    uint32_t id;
    uint32_t format;
    uint32_t flags;
    std::array<uint32_t, 2> extent;
};

struct TextureSetup {
    std::function<bool(const AtlasPage&)> create_atlas;
    std::function<bool(uint32_t id, const FretTransientDesc&)> create_transient;
};

struct TextureUse {
    FretResourceRef texture;
    uint32_t usage;
};

struct GraphPass {
    enum class Kind { upload, copy, graphics };

    Kind kind;
    FretPassDesc desc;
    std::vector<TextureUse> textures;
    std::function<bool(const FretReferenceRecorder&)> execute;
};

// Take ownership of each node and execute nodes in the order received. The upload node writes the
// instance buffer read by graphics. Import root and external resources in the host graph.
using AddGraphPass = std::function<bool(GraphPass)>;
bool unreal_rdg(const FretRenderPacket&, const TextureSetup&, const AddGraphPass&);

// Enqueue from the session thread. Invoke the event on the render thread with a live graph.
using UnityEvent = std::function<bool(const TextureSetup&, const AddGraphPass&)>;
using EnqueueUnityEvent = std::function<bool(UnityEvent)>;
bool unity_native(const FretRenderPacket&, const EnqueueUnityEvent&);

struct GodotHooks {
    TextureSetup textures;
    FretReferenceRecorder recorder;
    std::function<bool(const AtlasPage&, std::span<const uint8_t>)> texture_update;
};
bool godot_rd(const FretRenderPacket&, const GodotHooks&);

struct VulkanHooks {
    TextureSetup textures;
    FretReferenceRecorder recorder;
    std::function<bool(std::span<const TextureUse>)> barriers;
    std::function<bool(const FretAtlasOp&, FretBytes, uint64_t buffer_offset,
                       uint32_t row_length_texels)> copy_shelf;
};
bool raw_vulkan(const FretRenderPacket&, const VulkanHooks&, uint64_t upload_base);

namespace detail {

inline AtlasPage page_of(const FretAtlasOp& op) {
    return {op.page, op.format, op.flags, {op.page_extent[0], op.page_extent[1]}};
}

inline uint32_t bytes_per_texel(const FretAtlasOp& op) {
    return op.format == FRET_FORMAT_R8_UNORM ? 1u : 4u;
}

inline bool create_textures(const FretRenderPacket& packet, const TextureSetup& host) {
    std::unordered_set<uint32_t> created;
    for (const auto& op : std::span(packet.atlas_ops, packet.atlas_op_count)) {
        if (created.insert(op.page).second && (!host.create_atlas || !host.create_atlas(page_of(op)))) {
            return false;
        }
    }
    for (std::size_t i = 0; i < packet.transient_count; ++i) {
        if (!host.create_transient || !host.create_transient(static_cast<uint32_t>(i), packet.transients[i])) {
            return false;
        }
    }
    return true;
}

inline std::vector<TextureUse> pass_uses(const FretRenderPacket& packet, const FretPassDesc& pass) {
    if (pass.kind == FRET_PASS_COPY_RECT) {
        return {{pass.copy_source, FRET_USAGE_COPY_SRC}, {pass.target, FRET_USAGE_COPY_DST}};
    }

    std::vector<TextureUse> uses{{pass.target, FRET_USAGE_ATTACHMENT}};
    for (std::size_t i = 0; i < pass.commands.count; ++i) {
        const auto& cmd = packet.commands[pass.commands.start + i];
        for (auto texture : {cmd.source, cmd.secondary_source}) {
            const bool present = std::any_of(uses.begin(), uses.end(), [texture](const TextureUse& use) {
                return texture.kind == use.texture.kind && texture.id == use.texture.id;
            });
            if (texture.kind != FRET_RESOURCE_NONE && !present) {
                uses.push_back({texture, FRET_USAGE_SAMPLED});
            }
        }
    }
    return uses;
}

template<class T>
std::vector<T> copy_range(const T* data, std::size_t count) {
    return count ? std::vector<T>(data, data + count) : std::vector<T>();
}

// Copy while the session borrow is live. The aliasing shared pointer keeps the vectors alive
// through deferred graph execution. Only the ABI view is published to graph callbacks.
inline std::shared_ptr<const FretRenderPacket> snapshot(const FretRenderPacket& packet) {
    struct Snapshot {
        FretRenderPacket view;
        std::vector<FretAtlasOp> atlas;
        std::vector<FretTransientDesc> transients;
        std::vector<FretPassDesc> passes;
        std::vector<FretRenderCmd> commands;
        std::vector<uint8_t> instances;
        std::vector<uint8_t> staging;
        std::vector<uint8_t> material;
    };
    auto owner = std::make_shared<Snapshot>(Snapshot{
        packet,
        copy_range(packet.atlas_ops, packet.atlas_op_count),
        copy_range(packet.transients, packet.transient_count),
        copy_range(packet.passes, packet.pass_count),
        copy_range(packet.commands, packet.command_count),
        copy_range(packet.instance_ssbo.data, packet.instance_ssbo.len),
        copy_range(packet.atlas_staging.data, packet.atlas_staging.len),
        copy_range(packet.material_payloads.data, packet.material_payloads.len),
    });
    auto& view = owner->view;
    view.atlas_ops = owner->atlas.data();
    view.transients = owner->transients.data();
    view.passes = owner->passes.data();
    view.commands = owner->commands.data();
    view.instance_ssbo.data = owner->instances.data();
    view.atlas_staging.data = owner->staging.data();
    view.material_payloads.data = owner->material.data();
    return {owner, &view};
}

inline bool add_graph_frame(const std::shared_ptr<const FretRenderPacket>& frame,
                            const TextureSetup& setup, const AddGraphPass& add) {
    if (!add || !create_textures(*frame, setup)) return false;
    if (frame->instance_ssbo.len || frame->atlas_op_count) {
        std::vector<TextureUse> atlas_uses;
        std::unordered_set<uint32_t> pages;
        for (const auto& op : std::span(frame->atlas_ops, frame->atlas_op_count)) {
            if (pages.insert(op.page).second) {
                atlas_uses.push_back({{FRET_RESOURCE_ATLAS, op.page}, FRET_USAGE_COPY_DST});
            }
        }
        if (!add({GraphPass::Kind::upload, {}, std::move(atlas_uses), [frame](const auto& recorder) {
            return fret_reference_uploads(frame.get(), &recorder) != 0;
        }})) return false;
    }
    for (std::size_t i = 0; i < frame->pass_count; ++i) {
        const auto& desc = frame->passes[i];
        const auto kind = desc.kind == FRET_PASS_COPY_RECT ? GraphPass::Kind::copy : GraphPass::Kind::graphics;
        if (!add({kind, desc, pass_uses(*frame, desc), [frame, i](const auto& recorder) {
            return fret_reference_replay_pass(frame.get(), i, &recorder) != 0;
        }})) return false;
    }
    return true;
}

} // namespace detail
} // namespace fret::reference

#endif
