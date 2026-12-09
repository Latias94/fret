#include "bridges.hpp"

#include <limits>

namespace fret::reference {

bool raw_vulkan(const FretRenderPacket& packet, const VulkanHooks& host, uint64_t upload_base) {
    if ((packet.atlas_op_count && upload_base % 4) || !host.barriers ||
        !detail::create_textures(packet, host.textures)) {
        return false;
    }
    struct Upload {
        const VulkanHooks& host;
        uint64_t base;
    } state{host, upload_base};

    FretReferenceRecorder uploads{};
    uploads.user = &state;
    uploads.upload_instances = [](void* user, FretBytes bytes) {
        const auto& recorder = static_cast<Upload*>(user)->host.recorder;
        return recorder.upload_instances ? recorder.upload_instances(recorder.user, bytes) : 0;
    };
    uploads.upload_shelf = [](void* user, const FretAtlasOp* op, FretBytes bytes) noexcept -> int {
        const auto& [host, base] = *static_cast<Upload*>(user);
        const TextureUse write{{FRET_RESOURCE_ATLAS, op->page}, FRET_USAGE_COPY_DST};
        if (!host.copy_shelf || op->staging.start > std::numeric_limits<uint64_t>::max() - base) {
            return 0;
        }
        try {
            // VkBufferImageCopy takes a row length in texels and a buffer-relative byte offset.
            return host.barriers(std::span(&write, 1)) &&
                   host.copy_shelf(*op, bytes, base + op->staging.start, op->row_pitch / detail::bytes_per_texel(*op));
        } catch (...) {
            return 0;
        }
    };
    if (!fret_reference_uploads(&packet, &uploads)) return false;

    for (std::size_t i = 0; i < packet.pass_count; ++i) {
        const auto uses = detail::pass_uses(packet, packet.passes[i]);
        // Transition every sampled image and attachment before vkCmdBeginRendering.
        if (!host.barriers(uses) || !fret_reference_replay_pass(&packet, i, &host.recorder)) return false;
    }
    return true;
}

} // namespace fret::reference
