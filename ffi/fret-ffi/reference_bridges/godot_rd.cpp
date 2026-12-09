#include "bridges.hpp"

#include <cstring>
#include <map>

namespace fret::reference {

bool godot_rd(const FretRenderPacket& packet, const GodotHooks& host) {
    struct Page {
        AtlasPage desc;
        std::vector<uint8_t> texels;
    };
    struct Upload {
        const FretReferenceRecorder& recorder;
        std::map<uint32_t, Page> pages;
    } state{host.recorder, {}};
    if (!detail::create_textures(packet, host.textures)) return false;

    FretReferenceRecorder uploads{};
    uploads.user = &state;
    uploads.upload_instances = [](void* user, FretBytes bytes) {
        const auto& recorder = static_cast<Upload*>(user)->recorder;
        return recorder.upload_instances ? recorder.upload_instances(recorder.user, bytes) : 0;
    };
    uploads.upload_shelf = [](void* user, const FretAtlasOp* op, FretBytes bytes) noexcept -> int {
        try {
            auto& pages = static_cast<Upload*>(user)->pages;
            const auto desc = detail::page_of(*op);
            const auto bpp = detail::bytes_per_texel(*op);
            auto [entry, inserted] = pages.try_emplace(desc.id, Page{desc, {}});
            auto& page = entry->second;
            const uint64_t pitch = uint64_t{desc.extent[0]} * bpp;
            if (inserted) {
                if (desc.extent[1] > page.texels.max_size() / pitch) return 0;
                page.texels.resize(static_cast<std::size_t>(pitch * desc.extent[1]));
            } else if (page.desc.format != desc.format || page.desc.extent != desc.extent ||
                       page.desc.flags != desc.flags) {
                return 0;
            }
            for (std::size_t row = 0; row < op->extent[1]; ++row) {
                const auto offset = (op->origin[1] + row) * pitch + uint64_t{op->origin[0]} * bpp;
                std::memcpy(page.texels.data() + offset, bytes.data + row * op->row_pitch,
                            static_cast<std::size_t>(op->extent[0]) * bpp);
            }
            return 1;
        } catch (...) {
            return 0;
        }
    };
    if (!fret_reference_uploads(&packet, &uploads)) return false;
    for (const auto& [id, page] : state.pages) {
        if (!host.texture_update || !host.texture_update(page.desc, page.texels)) return false;
    }

    // RenderingDevice receives tightly packed pages before the first draw list. The C recorder
    // ends each draw list before calling the host's texture_copy hook.
    for (std::size_t i = 0; i < packet.pass_count; ++i) {
        if (!fret_reference_replay_pass(&packet, i, &host.recorder)) return false;
    }
    return true;
}

} // namespace fret::reference
