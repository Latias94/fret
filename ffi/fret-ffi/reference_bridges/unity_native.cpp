#include "bridges.hpp"

namespace fret::reference {

bool unity_native(const FretRenderPacket& packet, const EnqueueUnityEvent& enqueue) {
    if (!enqueue) return false;
    // The plugin event owns this copy until the render thread schedules the graph nodes.
    return enqueue([frame = detail::snapshot(packet)](const TextureSetup& setup, const AddGraphPass& add) {
        return detail::add_graph_frame(frame, setup, add);
    });
}

} // namespace fret::reference
