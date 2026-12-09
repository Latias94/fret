#ifndef FRET_REFERENCE_REPLAY_H_INCLUDED
#define FRET_REFERENCE_REPLAY_H_INCLUDED

#include "../include/fret_render.h"

#ifdef __cplusplus
extern "C" {
#endif

/* Each hook returns nonzero on success. Callers discard the recording on failure.
 * These hooks live entirely in the host bridge. Fret returns data. */
typedef struct FretReferenceRecorder {
    void *user;
    int (*upload_instances)(void *user, FretBytes bytes);
    int (*upload_shelf)(void *user, const FretAtlasOp *op, FretBytes bytes);
    int (*copy_rect)(void *user, const FretPassDesc *pass);
    int (*begin_graphics)(void *user, const FretPassDesc *pass);
    int (*end_graphics)(void *user);
    int (*draw)(void *user, const FretRenderCmd *cmd, const FretShaderGlobals *globals,
                const uint32_t scissor[4]);
    int (*host_slot)(void *user, const FretRenderCmd *cmd, const FretGpuInstance *instance,
                     const FretShaderGlobals *globals, const uint32_t scissor[4]);
    int (*custom_material)(void *user, const FretRenderCmd *cmd, const FretGpuInstance *instance,
                           FretBytes payload, const FretShaderGlobals *globals,
                           const uint32_t scissor[4]);
    int (*texture_alpha_mode)(void *user, uint32_t host_texture_id, uint32_t *mode);
} FretReferenceRecorder;

/* The graph examples record uploads and individual passes in separate execution callbacks.
 * Keep the original pass indices so resource lifetime checks use the whole packet. */
int fret_reference_uploads(const FretRenderPacket *packet, const FretReferenceRecorder *recorder);
int fret_reference_replay_pass(const FretRenderPacket *packet, size_t pass_idx,
                               const FretReferenceRecorder *recorder);

/* Upload and record a producer-owned packet in immediate mode. */
int fret_reference_replay(const FretRenderPacket *packet, const FretReferenceRecorder *recorder);

#ifdef __cplusplus
}
#endif

#endif
