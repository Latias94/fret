#include "fret.hpp"

#include <algorithm>
#include <array>
#include <cstddef>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <fstream>
#include <iterator>
#include <new>
#include <source_location>
#include <string>
#include <type_traits>
#include <utility>

namespace {

using fret::Status;

static_assert(std::is_nothrow_move_constructible_v<fret::Context>);
static_assert(std::is_nothrow_move_assignable_v<fret::Session>);
static_assert(!std::is_copy_constructible_v<fret::Context>);
static_assert(!std::is_copy_constructible_v<fret::Session>);

void check(bool condition, std::source_location where = std::source_location::current()) {
    if (!condition) {
        std::fprintf(stderr, "%s:%u: check failed\n", where.file_name(), where.line());
        std::abort();
    }
}

using AllocationCount = std::size_t;

std::align_val_t allocation_alignment(std::size_t alignment) {
    return std::align_val_t{std::max(alignment, alignof(std::max_align_t))};
}

extern "C" void* smoke_alloc(void* data, std::size_t size, std::size_t alignment) {
    auto* allocation = ::operator new(size, allocation_alignment(alignment), std::nothrow);
    if (allocation != nullptr) {
        ++*static_cast<AllocationCount*>(data);
    }
    return allocation;
}

extern "C" void smoke_free(void* data, void* allocation, std::size_t, std::size_t alignment) {
    --*static_cast<AllocationCount*>(data);
    ::operator delete(allocation, allocation_alignment(alignment));
}

extern "C" void* smoke_realloc(void* data, void* allocation, std::size_t old_size,
                               std::size_t new_size, std::size_t alignment) {
    auto* replacement = smoke_alloc(data, new_size, alignment);
    if (replacement != nullptr) {
        std::memcpy(replacement, allocation, std::min(old_size, new_size));
        smoke_free(data, allocation, old_size, alignment);
    }
    return replacement;
}

extern "C" FretStatus smoke_pull_rows(void* data, std::uint64_t first, std::uint32_t count,
                                      FretVirtualRows* out) {
    *out = {static_cast<const FretVirtualRow*>(data) + first, count, 0};
    return FRET_OK;
}

std::string read_file(const char* path) {
    std::ifstream input(path, std::ios::binary);
    check(input.is_open());
    return {std::istreambuf_iterator<char>(input), std::istreambuf_iterator<char>()};
}

void check_unload(fret::Session& session, const char* asset_path, const char* hash_path) {
    const auto asset = read_file(asset_path);
    const auto hash = read_file(hash_path);
    FretAssetDesc desc{};
    desc.bytes = fret::to_bytes(asset);
    check(hash.size() == sizeof(desc.host_schema_hash));
    std::memcpy(desc.host_schema_hash, hash.data(), hash.size());

    check(session.load_fretb(desc) == Status::Ok);
    const auto frame = session.frame();
    check(frame && !frame.value.commands().empty());
    const auto old_node = session.find_node("target");
    check(old_node && old_node.value.id != 0);
    check(session.unload_fretb() == Status::Ok);
    check(session.find_node("target").status == Status::NotFound);
    check(session.bind_telemetry(0, old_node.value) == Status::StaleHandle);
    check(session.pointer(fret::PointerPhase::Move, 0, 0).status == Status::Busy);

    check(session.load_fretb(desc) == Status::Ok);
    check(session.navigate(fret::NavDirection::Confirm, 0).status == Status::Busy);
    check(session.frame().status == Status::Ok);
    const auto new_node = session.find_node("target");
    check(new_node && new_node.value.id != old_node.value.id);
    check(session.resume() == Status::Ok);
    check(session.focus(old_node.value) == Status::StaleHandle);
    check(session.bind_telemetry(0, new_node.value) == Status::Ok);
    check(session.pointer(fret::PointerPhase::Move, 0, 0).status == Status::Ok);
}

} // namespace

// Optionally pass an App .fretb with a painted &target node and its 16-byte HostSchemaHash file.
int main(int argc, char** argv) {
    check(argc == 1 || argc == 3);
    check(fret::abi_version() == FRET_ABI_VERSION);

    AllocationCount live_allocations = 0;
    FretContextDesc context_desc{};
    context_desc.allocator = {smoke_alloc, smoke_realloc, smoke_free, &live_allocations};
    FretVirtualRow rows[] = {{17, fret::to_bytes("First")}, {42, fret::to_bytes("Second")}};
    FretSessionDesc session_desc{};
    session_desc.rows = {smoke_pull_rows, rows, 2};

    fret::Session session;
    {
        auto created = fret::Context::create(context_desc);
        check(created && created.value);
        auto context = std::move(created.value);
        check(created.value.create_session().status == Status::StaleHandle);
        auto opened = context.create_session(session_desc);
        check(opened && opened.value);
        session = std::move(opened.value);
        check(opened.value.frame().status == Status::StaleHandle);
    }
    check(live_allocations > 0);

    FretFrameDesc frame_desc{};
    frame_desc.width = 64;
    frame_desc.height = 32;
    frame_desc.scale = 2;
    const auto frame = session.frame(frame_desc);
    check(frame && frame.value.raw.target_extent[0] == 128 && frame.value.raw.target_extent[1] == 64);
    check(frame.value.commands().empty() && frame.value.instance_ssbo().empty());
    const auto shader = fret::shader_module(fret::ShaderFormat::Spirv);
    check(shader.code().size() > 4 && shader.code()[0] == 0x03 && shader.code()[1] == 0x02);
    check(!shader.vertex_entry().empty() && !shader.fragment_entry().empty());

    const auto telemetry = session.telemetry();
    check(telemetry && telemetry.value);
    const auto slot = telemetry.value.begin_write();
    check(slot && slot.value != nullptr);
    *slot.value = {};
    slot.value->translation[0][0] = 1.25F;
    check(telemetry.value.begin_write().status == Status::Busy);
    check(telemetry.value.publish() == Status::Ok);
    const auto tick = session.tick_telemetry();
    check(tick && tick.value == 0);
    check(telemetry.value.begin_write().status == Status::Ok);
    check(telemetry.value.discard() == Status::Ok);

    const auto window = session.pull_virtual_rows(1, 8);
    check(window && window.value.size() == 1 && window.value.data() == rows + 1);
    check(window.value[0].key == 42 && fret::text_view(window.value[0].label) == "Second");
    check(session.set_virtual_window({}) == Status::StaleHandle);

    const auto path = session.intern("host.amount");
    check(path && path.value.id != 0);
    // One little-endian boolean patch, including the path symbol and a true value.
    std::array<std::uint8_t, 13> patch{FRET_PATCH_BOOL, 0, 0, 0, 5, 0, 0, 0, 0, 0, 0, 0, 1};
    for (std::size_t i = 0; i < sizeof(path.value.id); ++i) {
        patch[8 + i] = static_cast<std::uint8_t>(path.value.id >> (8 * i));
    }
    check(session.apply_patch(patch) == Status::Ok);
    const auto actions = session.take_actions();
    check(actions && actions.value.actions().size() == 1);
    const auto& receipt = actions.value.actions().front();
    check(static_cast<fret::ActionKind>(receipt.kind) == fret::ActionKind::PatchResult);
    check(static_cast<Status>(receipt.status) == Status::Rejected);
    check(actions.value.text(receipt.name).empty());
    const auto drained = session.take_actions();
    check(drained && drained.value.actions().empty());

    check(session.announce("Ready", fret::A11yPriority::Polite) == Status::Ok);
    const auto alerts = session.pull_a11y();
    check(alerts && alerts.value.size() == 1 && fret::text_view(alerts.value.front().text) == "Ready");
    check(session.find_node("missing").status == Status::NotFound);
    check(session.cancel_all(fret::CancelReason::OsOverlay) == Status::Ok);
    const std::array<std::uint8_t, 1> text{'x'};
    check(session.text(text).status == Status::Busy);
    check(session.resume() == Status::Ok);
    check(session.text("x").status == Status::Ok);
    check(session.pointer(fret::PointerPhase::Move, 0, 0).status == Status::Ok);
    check(session.navigate(fret::NavDirection::Confirm, 0).status == Status::Ok);

    auto replacement_context = fret::Context::create();
    check(replacement_context && replacement_context.value);
    auto replacement = replacement_context.value.create_session();
    check(replacement && replacement.value);
    session = std::move(replacement.value);
    check(live_allocations == 0);
    replacement_context.value = {};
    check(session.frame().status == Status::Ok);
    check(session.unload_fretb() == Status::NotFound);
    if (argc == 3) {
        check_unload(session, argv[1], argv[2]);
    }
    check(session.reset() == Status::Ok);
    check(session.frame().status == Status::StaleHandle);
}
