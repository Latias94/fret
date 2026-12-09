#include "bridges.hpp"

namespace fret::reference {

bool unreal_rdg(const FretRenderPacket& packet, const TextureSetup& setup, const AddGraphPass& add) {
    // RDG Setup creates graph textures and declares the attachment and sampled SRVs per node.
    // Capture owned frame storage in the execution lambdas before returning to the session.
    return detail::add_graph_frame(detail::snapshot(packet), setup, add);
}

} // namespace fret::reference
