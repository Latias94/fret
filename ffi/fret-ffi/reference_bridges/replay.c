#include "replay.h"

#include <math.h>
#include <string.h>

static int range_fits(FretRange32 range, size_t length) {
    return range.start <= length && range.count <= length - range.start;
}

static uint64_t max_u64(uint64_t a, uint64_t b) { return a > b ? a : b; }
static uint64_t min_u64(uint64_t a, uint64_t b) { return a < b ? a : b; }

static int rebase_scissor(const uint32_t source[4], const uint32_t origin[2],
                          const uint32_t extent[2], uint32_t local[4]) {
    size_t axis;
    for (axis = 0; axis < 2; ++axis) {
        uint64_t low = max_u64(source[axis], origin[axis]);
        uint64_t high = min_u64((uint64_t)source[axis] + source[axis + 2],
                               (uint64_t)origin[axis] + extent[axis]);
        if (low >= high) return 0;
        local[axis] = (uint32_t)(low - origin[axis]);
        local[axis + 2] = (uint32_t)(high - low);
    }
    return 1;
}

static int texture_region(const FretRenderPacket *packet, FretResourceRef texture,
                          uint32_t usage, size_t pass_idx,
                          uint32_t origin[2], uint32_t extent[2]) {
    origin[0] = 0;
    origin[1] = 0;
    if (texture.kind == FRET_RESOURCE_TARGET && texture.id == 0) {
        memcpy(extent, packet->target_extent, sizeof(packet->target_extent));
    } else if (texture.kind == FRET_RESOURCE_TRANSIENT && texture.id < packet->transient_count) {
        const FretTransientDesc *desc = &packet->transients[texture.id];
        if ((desc->usage & usage) == 0 || pass_idx < desc->first_pass_idx ||
            pass_idx > desc->last_pass_idx) return 0;
        memcpy(origin, desc->origin, sizeof(desc->origin));
        memcpy(extent, desc->extent, sizeof(desc->extent));
    } else {
        return 0;
    }
    return extent[0] != 0 && extent[1] != 0;
}

static int fits_rectangle(const uint32_t origin[2], const uint32_t extent[2], const uint32_t texture[2]) {
    return extent[0] != 0 && extent[1] != 0 &&
           (uint64_t)origin[0] + extent[0] <= texture[0] &&
           (uint64_t)origin[1] + extent[1] <= texture[1];
}

static int sampled_resource(const FretRenderPacket *packet, FretResourceRef resource,
                            FretResourceRef attachment, size_t pass_idx) {
    size_t i;
    uint32_t origin[2], extent[2];
    switch (resource.kind) {
    case FRET_RESOURCE_NONE: return resource.id == 0;
    case FRET_RESOURCE_EXTERNAL_TEXTURE: return 1;
    case FRET_RESOURCE_TRANSIENT:
        return !(attachment.kind == resource.kind && attachment.id == resource.id) &&
               texture_region(packet, resource, FRET_USAGE_SAMPLED, pass_idx, origin, extent);
    case FRET_RESOURCE_ATLAS:
        for (i = 0; i < packet->atlas_op_count; ++i) {
            if (packet->atlas_ops[i].page == resource.id) return 1;
        }
        return 0;
    default: return 0;
    }
}

static int graphics(const FretRenderPacket *packet, const FretReferenceRecorder *recorder,
                    const FretPassDesc *pass, size_t pass_idx) {
    uint32_t origin[2], extent[2];
    size_t i;
    int ok = 1;
    if (!range_fits(pass->commands, packet->command_count) ||
        !texture_region(packet, pass->target, FRET_USAGE_ATTACHMENT, pass_idx, origin, extent) ||
        (pass->load != FRET_LOAD && pass->load != FRET_CLEAR_TRANSPARENT) ||
        !recorder->begin_graphics(recorder->user, pass)) return 0;

    for (i = 0; i < pass->commands.count; ++i) {
        const FretRenderCmd *cmd = &packet->commands[pass->commands.start + i];
        FretShaderGlobals globals = {{0, 0}, {0, 0}, 0, 0, 0, 0};
        FretGpuInstance instance;
        uint32_t scissor[4];
        FretBytes payload = {NULL, 0};
        if (cmd->instances.count == 0 ||
            !range_fits(cmd->instances, packet->auxiliary.start / FRET_INSTANCE_STRIDE) ||
            !range_fits(cmd->payload, packet->material_payloads.len) ||
            !sampled_resource(packet, cmd->source, pass->target, pass_idx) ||
            !sampled_resource(packet, cmd->secondary_source, pass->target, pass_idx)) {
            ok = 0;
            break;
        }
        if (!rebase_scissor(cmd->scissor, origin, extent, scissor)) continue;
        globals.target_origin[0] = (float)origin[0];
        globals.target_origin[1] = (float)origin[1];
        globals.inv_target_extent[0] = 1.0f / (float)extent[0];
        globals.inv_target_extent[1] = 1.0f / (float)extent[1];
        globals.scale = packet->scale;
        globals.first_instance = cmd->instances.start;
        globals.auxiliary_base_word = packet->auxiliary.start / 16;
        if (cmd->source.kind == FRET_RESOURCE_EXTERNAL_TEXTURE &&
            (!recorder->texture_alpha_mode ||
             !recorder->texture_alpha_mode(recorder->user, cmd->source.id, &globals.texture_alpha_mode) ||
             globals.texture_alpha_mode > FRET_TEXTURE_ALPHA_OPAQUE)) {
            ok = 0;
            break;
        }
        memcpy(&instance, packet->instance_ssbo.data + (size_t)cmd->instances.start * FRET_INSTANCE_STRIDE,
               sizeof(instance));
        if (cmd->payload.count != 0) {
            payload.data = packet->material_payloads.data + cmd->payload.start;
            payload.len = cmd->payload.count;
        }
        switch (cmd->kind) {
        case FRET_CMD_DRAW:
        case FRET_CMD_DRAW_REPLACE:
            ok = cmd->vertex_count == 4 && recorder->draw(recorder->user, cmd, &globals, scissor);
            break;
        case FRET_CMD_HOST_RENDER_SLOT:
            ok = pass->target.kind == FRET_RESOURCE_TARGET && cmd->instances.count == 1 &&
                 recorder->host_slot && recorder->host_slot(recorder->user, cmd, &instance, &globals, scissor);
            break;
        case FRET_CMD_CUSTOM_MATERIAL:
            ok = cmd->instances.count == 1 && recorder->custom_material &&
                 recorder->custom_material(recorder->user, cmd, &instance, payload, &globals, scissor);
            break;
        default: ok = 0; break;
        }
        if (!ok) break;
    }
    return recorder->end_graphics(recorder->user) && ok;
}

static int valid_packet(const FretRenderPacket *packet) {
    if (!packet ||
        (packet->transient_count && !packet->transients) || (packet->pass_count && !packet->passes) ||
        (packet->command_count && !packet->commands) || (packet->atlas_op_count && !packet->atlas_ops) ||
        (packet->instance_ssbo.len && !packet->instance_ssbo.data) ||
        (packet->material_payloads.len && !packet->material_payloads.data) ||
        (packet->atlas_staging.len && !packet->atlas_staging.data) ||
        !isfinite(packet->scale) || packet->scale <= 0.0f ||
        packet->auxiliary.start % FRET_INSTANCE_STRIDE != 0 || packet->auxiliary.count % 16 != 0 ||
        !range_fits(packet->auxiliary, packet->instance_ssbo.len) ||
        packet->instance_ssbo.len - packet->auxiliary.start != packet->auxiliary.count) return 0;
    return 1;
}

int fret_reference_uploads(const FretRenderPacket *packet, const FretReferenceRecorder *recorder) {
    size_t i;
    if (!valid_packet(packet) || !recorder || !recorder->upload_instances || !recorder->upload_shelf) return 0;
    if (packet->instance_ssbo.len && !recorder->upload_instances(recorder->user, packet->instance_ssbo)) return 0;
    for (i = 0; i < packet->atlas_op_count; ++i) {
        const FretAtlasOp *op = &packet->atlas_ops[i];
        FretBytes bytes;
        uint32_t bpp = op->format == FRET_FORMAT_R8_UNORM ? 1u : 4u;
        if ((op->format != FRET_FORMAT_R8_UNORM && op->format != FRET_FORMAT_RGBA8_UNORM_SRGB) ||
            op->row_pitch == 0 || op->row_pitch % 256 != 0 || op->staging.start % 512 != 0 ||
            (uint64_t)op->extent[0] * bpp > op->row_pitch ||
            (uint64_t)op->extent[1] * op->row_pitch != op->staging.count ||
            !fits_rectangle(op->origin, op->extent, op->page_extent) ||
            !range_fits(op->staging, packet->atlas_staging.len)) return 0;
        bytes.data = packet->atlas_staging.data + op->staging.start;
        bytes.len = op->staging.count;
        if (!recorder->upload_shelf(recorder->user, op, bytes)) return 0;
    }
    return 1;
}

int fret_reference_replay_pass(const FretRenderPacket *packet, size_t pass_idx,
                               const FretReferenceRecorder *recorder) {
    const FretPassDesc *pass;
    uint32_t origin[2], from[2], to[2];
    if (!valid_packet(packet) || !recorder || pass_idx >= packet->pass_count) return 0;
    pass = &packet->passes[pass_idx];
    if (pass->kind == FRET_PASS_GRAPHICS) {
        return recorder->begin_graphics && recorder->end_graphics && recorder->draw &&
               graphics(packet, recorder, pass, pass_idx);
    }
    if (pass->kind == FRET_PASS_COPY_RECT) {
        return recorder->copy_rect && pass->commands.count == 0 &&
               (pass->target.kind != pass->copy_source.kind || pass->target.id != pass->copy_source.id) &&
               texture_region(packet, pass->copy_source, FRET_USAGE_COPY_SRC, pass_idx, origin, from) &&
               texture_region(packet, pass->target, FRET_USAGE_COPY_DST, pass_idx, origin, to) &&
               fits_rectangle(pass->copy_source_origin, pass->copy_extent, from) &&
               fits_rectangle(pass->copy_target_origin, pass->copy_extent, to) &&
               recorder->copy_rect(recorder->user, pass);
    }
    return 0;
}

int fret_reference_replay(const FretRenderPacket *packet, const FretReferenceRecorder *recorder) {
    size_t i;
    if (!fret_reference_uploads(packet, recorder)) return 0;
    for (i = 0; i < packet->pass_count; ++i) {
        if (!fret_reference_replay_pass(packet, i, recorder)) return 0;
    }
    return 1;
}
