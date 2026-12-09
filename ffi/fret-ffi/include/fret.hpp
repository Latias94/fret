#ifndef FRET_HPP_INCLUDED
#define FRET_HPP_INCLUDED

#include "fret.h"

#include <cstdint>
#include <memory>
#include <new>
#include <span>
#include <string_view>
#include <utility>

namespace fret {

// The call discipline in fret.h applies here. Serialize UI calls and teardown per pool.
// Use output values only on success. After Panic, drop the affected session or all owners
// of the affected context.
enum class [[nodiscard]] Status : FretStatus {
    Ok = FRET_OK,
    InvalidArgument = FRET_ERR_INVALID_ARGUMENT,
    StaleHandle = FRET_ERR_STALE_HANDLE,
    Capacity = FRET_ERR_CAPACITY,
    OutOfMemory = FRET_ERR_OUT_OF_MEMORY,
    Asset = FRET_ERR_ASSET,
    Unsupported = FRET_ERR_UNSUPPORTED,
    Busy = FRET_ERR_BUSY,
    Rejected = FRET_ERR_REJECTED,
    Panic = FRET_ERR_PANIC,
    NotFound = FRET_ERR_NOT_FOUND,
};

enum class PointerPhase : std::uint32_t {
    Move = FRET_POINTER_MOVE,
    Down = FRET_POINTER_DOWN,
    Up = FRET_POINTER_UP,
    Cancel = FRET_POINTER_CANCEL,
    Leave = FRET_POINTER_LEAVE,
};

enum class NavDirection : std::uint32_t {
    Up = FRET_NAV_UP,
    Down = FRET_NAV_DOWN,
    Left = FRET_NAV_LEFT,
    Right = FRET_NAV_RIGHT,
    Confirm = FRET_NAV_CONFIRM,
    Cancel = FRET_NAV_CANCEL,
};

enum class CancelReason : std::uint32_t {
    ControllerDisconnected = FRET_CANCEL_CONTROLLER_DISCONNECTED,
    OsOverlay = FRET_CANCEL_OS_OVERLAY,
    Host = FRET_CANCEL_HOST,
};

enum class A11yPriority : std::uint32_t {
    Polite = FRET_A11Y_POLITE,
    Assertive = FRET_A11Y_ASSERTIVE,
};

enum class ShaderFormat : std::uint32_t {
    Hlsl = FRET_SHADER_HLSL,
    Spirv = FRET_SHADER_SPIRV,
    Msl = FRET_SHADER_MSL,
};

enum class ActionKind : std::uint32_t {
    Trigger = FRET_ACTION_TRIGGER,
    Edit = FRET_ACTION_EDIT,
    Settlement = FRET_ACTION_SETTLEMENT,
    PatchResult = FRET_ACTION_PATCH_RESULT,
    Other = FRET_ACTION_OTHER,
};

enum class EditPhase : std::uint32_t {
    Begin = FRET_PHASE_BEGIN,
    Live = FRET_PHASE_LIVE,
    Commit = FRET_PHASE_COMMIT,
    Cancel = FRET_PHASE_CANCEL,
};

enum class EditMode : std::uint32_t {
    Absolute = FRET_EDIT_ABSOLUTE,
    Relative = FRET_EDIT_RELATIVE,
    Ratio = FRET_EDIT_RATIO,
};

template <class T>
struct [[nodiscard]] Result {
    Status status;
    T value;

    explicit operator bool() const noexcept { return status == Status::Ok; }
};

using ByteSpan = std::span<const std::uint8_t>;

// These conversions preserve the original borrow, length and embedded NULs.
[[nodiscard]] constexpr ByteSpan bytes_view(FretBytes bytes) noexcept {
    return {bytes.data, bytes.len};
}

[[nodiscard]] inline std::string_view text_view(ByteSpan utf8) noexcept {
    if (utf8.empty()) {
        return {};
    }
    return {reinterpret_cast<const char*>(utf8.data()), utf8.size()};
}

[[nodiscard]] inline std::string_view text_view(FretBytes utf8) noexcept {
    return text_view(bytes_view(utf8));
}

[[nodiscard]] constexpr FretBytes to_bytes(ByteSpan bytes) noexcept {
    return {bytes.data(), bytes.size()};
}

[[nodiscard]] inline FretBytes to_bytes(std::string_view utf8) noexcept {
    return {reinterpret_cast<const std::uint8_t*>(utf8.data()), utf8.size()};
}

// Read packet and action views before the next mutating UI call or session teardown.
// Copy the data before retaining it for asynchronous engine work.
struct RenderPacketView {
    FretRenderPacket raw{};

    [[nodiscard]] std::span<const FretAtlasOp> atlas_ops() const noexcept {
        return {raw.atlas_ops, raw.atlas_op_count};
    }
    [[nodiscard]] std::span<const FretTransientDesc> transients() const noexcept {
        return {raw.transients, raw.transient_count};
    }
    [[nodiscard]] std::span<const FretPassDesc> passes() const noexcept {
        return {raw.passes, raw.pass_count};
    }
    [[nodiscard]] std::span<const FretRenderCmd> commands() const noexcept {
        return {raw.commands, raw.command_count};
    }
    [[nodiscard]] ByteSpan instance_ssbo() const noexcept { return bytes_view(raw.instance_ssbo); }
    [[nodiscard]] ByteSpan atlas_staging() const noexcept { return bytes_view(raw.atlas_staging); }
    [[nodiscard]] ByteSpan material_payloads() const noexcept { return bytes_view(raw.material_payloads); }
};

struct ActionFrameView {
    FretActionFrame raw{};

    [[nodiscard]] std::span<const FretActionPod> actions() const noexcept {
        return {raw.actions, raw.count};
    }
    [[nodiscard]] ByteSpan string_tape() const noexcept { return bytes_view(raw.action_str_tape); }

    // An out-of-bounds range produces an empty view.
    [[nodiscard]] ByteSpan bytes(FretTapeRange range) const noexcept {
        const auto tape = string_tape();
        if (range.offset > tape.size() || range.len > tape.size() - range.offset) {
            return {};
        }
        return tape.subspan(range.offset, range.len);
    }
    [[nodiscard]] std::string_view text(FretTapeRange range) const noexcept {
        return text_view(bytes(range));
    }
};

// Shader modules and their entry point names have process lifetime.
struct ShaderModuleView {
    FretShaderModule raw{};

    [[nodiscard]] ByteSpan code() const noexcept { return bytes_view(raw.code); }
    [[nodiscard]] std::string_view vertex_entry() const noexcept { return text_view(raw.vertex_entry); }
    [[nodiscard]] std::string_view fragment_entry() const noexcept { return text_view(raw.fragment_entry); }
};

[[nodiscard]] inline ShaderModuleView shader_module(ShaderFormat format) noexcept {
    return {::fret_render_shader_module(static_cast<std::uint32_t>(format))};
}

[[nodiscard]] inline std::uint32_t abi_version() noexcept { return ::fret_abi_version(); }

// A zero id is empty. The noexcept deleter retains any parent state needed to destroy the handle.
template <class Handle, class Deleter>
class UniqueHandle {
public:
    UniqueHandle() noexcept = default;
    UniqueHandle(Handle handle, Deleter deleter) noexcept
        : handle_(handle), deleter_(std::move(deleter)) {}

    UniqueHandle(const UniqueHandle&) = delete;
    UniqueHandle& operator=(const UniqueHandle&) = delete;
    UniqueHandle(UniqueHandle&& other) noexcept
        : handle_(std::exchange(other.handle_, Handle{})), deleter_(std::move(other.deleter_)) {}
    UniqueHandle& operator=(UniqueHandle&& other) noexcept {
        if (this != &other) {
            (void)reset();
            deleter_ = std::move(other.deleter_);
            handle_ = std::exchange(other.handle_, Handle{});
        }
        return *this;
    }
    ~UniqueHandle() { (void)reset(); }

    [[nodiscard]] Handle get() const noexcept { return handle_; }
    [[nodiscard]] const Deleter& deleter() const noexcept { return deleter_; }
    explicit operator bool() const noexcept { return handle_.id != 0; }

    [[nodiscard]] Status reset() noexcept {
        const auto handle = std::exchange(handle_, Handle{});
        const auto status = handle.id != 0 ? deleter_(handle) : Status::Ok;
        deleter_ = Deleter{};
        return status;
    }

private:
    Handle handle_{};
    [[no_unique_address]] Deleter deleter_{};
};

namespace detail {

struct ContextState {
    FretContextPool pool{};
    FretContextHandle handle{};

    ContextState() noexcept = default;
    ContextState(const ContextState&) = delete;
    ContextState& operator=(const ContextState&) = delete;
    ~ContextState() {
        if (handle.id != 0) {
            (void)::fret_context_destroy(&pool, handle);
        }
    }
};

struct DestroySession {
    std::shared_ptr<ContextState> context;

    Status operator()(FretSessionHandle session) const noexcept {
        return static_cast<Status>(::fret_session_destroy(&context->pool, context->handle, session));
    }
};

} // namespace detail

// Channel A producer borrow. One producer may use this while the UI thread runs.
// Initialize every lane, then end the slot borrow with publish() or discard(). Quiesce
// the producer and end any reservation before the owning Session is destroyed or reset.
class Telemetry {
public:
    Telemetry() noexcept = default;
    explicit Telemetry(const FretTelemetryIngress* ingress) noexcept : ingress_(ingress) {}
    explicit operator bool() const noexcept { return ingress_ != nullptr; }

    Result<FretTelemetryBuffer*> begin_write() const noexcept {
        FretTelemetryBuffer* slot = nullptr;
        const auto status = static_cast<Status>(::fret_telemetry_begin_write(ingress_, &slot));
        return {status, slot};
    }
    Status publish() const noexcept { return static_cast<Status>(::fret_telemetry_publish(ingress_)); }
    Status discard() const noexcept { return static_cast<Status>(::fret_telemetry_discard(ingress_)); }

private:
    const FretTelemetryIngress* ingress_ = nullptr;
};

class Session {
public:
    Session() noexcept = default;
    explicit operator bool() const noexcept { return static_cast<bool>(handle_); }
    [[nodiscard]] FretSessionHandle get() const noexcept { return handle_.get(); }
    // End all borrows and quiesce telemetry before reset, destruction, or replacement.
    Status reset() noexcept { return handle_.reset(); }

    Status load_fretb(const FretAssetDesc& asset) noexcept {
        return call(::fret_session_load_fretb, &asset);
    }
    // Unload invalidates mounted node handles and suspends input until resume().
    Status unload_fretb() noexcept { return call(::fret_session_unload_fretb); }
    Status register_font(ByteSpan font) noexcept { return call(::fret_session_register_font, to_bytes(font)); }

    Result<RenderPacketView> frame(const FretFrameDesc& desc = {}) noexcept {
        RenderPacketView view{};
        const auto status = call(::fret_session_frame, &desc, &view.raw);
        return {status, view};
    }
    Result<FretNodeHandle> find_node(std::string_view key) noexcept {
        return read<FretNodeHandle>(::fret_session_find_node, to_bytes(key));
    }
    Result<FretNodeHandle> hit_test(float x, float y) noexcept {
        return read<FretNodeHandle>(::fret_session_hit_test, x, y);
    }

    Result<bool> pointer(PointerPhase phase, float x, float y, float dx = 0, float dy = 0) noexcept {
        return input(::fret_session_pointer, static_cast<std::uint32_t>(phase), x, y, dx, dy);
    }
    Result<bool> navigate(NavDirection direction, std::uint32_t seat) noexcept {
        return input(::fret_session_navigate, static_cast<std::uint32_t>(direction), seat);
    }
    Result<bool> text(ByteSpan utf8) noexcept { return input(::fret_session_text, to_bytes(utf8)); }
    Result<bool> text(std::string_view utf8) noexcept { return input(::fret_session_text, to_bytes(utf8)); }
    Status focus(FretNodeHandle node) noexcept { return call(::fret_session_focus, node); }
    Status cancel_all(CancelReason reason) noexcept {
        return call(::fret_session_cancel_all, static_cast<std::uint32_t>(reason));
    }
    Status resume() noexcept { return call(::fret_session_resume); }

    Status announce(std::string_view text, A11yPriority priority) noexcept {
        return call(::fret_session_announce, to_bytes(text), static_cast<std::uint32_t>(priority));
    }
    // Alerts and their text borrow session storage until the next mutating UI call or teardown.
    Result<std::span<const FretA11yAlert>> pull_a11y() noexcept {
        const auto result = read<FretA11yAlerts>(::fret_session_pull_a11y);
        return {result.status, {result.value.alerts, result.value.count}};
    }

    Result<Telemetry> telemetry() noexcept {
        const auto result = read<const FretTelemetryIngress*>(::fret_session_telemetry);
        return {result.status, Telemetry(result.value)};
    }
    Status bind_telemetry(std::uint32_t lane, FretNodeHandle node) noexcept {
        return call(::fret_session_bind_telemetry, lane, node);
    }
    Result<std::uint32_t> tick_telemetry() noexcept {
        return read<std::uint32_t>(::fret_session_tick_telemetry);
    }

    // Channel B rows and labels borrow host memory until the next provider call or teardown.
    Result<std::span<const FretVirtualRow>> pull_virtual_rows(std::uint64_t first, std::uint32_t count) noexcept {
        const auto result = read<FretVirtualRows>(::fret_session_pull_virtual_rows, first, count);
        return {result.status, {result.value.rows, result.value.count}};
    }
    Status set_virtual_window(const FretVirtualWindowDesc& window) noexcept {
        return call(::fret_session_set_virtual_window, &window);
    }

    // Channel C symbols, little-endian TLV patches, action tapes and edit settlement.
    Result<FretSymbolId> intern(std::string_view text) noexcept {
        return read<FretSymbolId>(::fret_session_intern, to_bytes(text));
    }
    Status apply_patch(ByteSpan tape) noexcept { return call(::fret_session_apply_patch, to_bytes(tape)); }
    Result<ActionFrameView> take_actions() noexcept {
        ActionFrameView view{};
        const auto status = call(::fret_session_take_actions, &view.raw);
        return {status, view};
    }
    Status settle_edit(std::uint64_t transaction, bool accepted, std::string_view message = {}) noexcept {
        return call(::fret_session_settle_edit, transaction, static_cast<std::uint32_t>(accepted), to_bytes(message));
    }

private:
    friend class Context;

    Session(FretSessionHandle handle, const std::shared_ptr<detail::ContextState>& context) noexcept
        : handle_(handle, {context}) {}

    Status call(auto function, auto... args) noexcept {
        if (!handle_) {
            return Status::StaleHandle;
        }
        auto& context = *handle_.deleter().context;
        return static_cast<Status>(function(&context.pool, context.handle, handle_.get(), args...));
    }

    template <class T>
    Result<T> read(auto function, auto... args) noexcept {
        T value{};
        const auto status = call(function, args..., &value);
        return {status, value};
    }

    Result<bool> input(auto function, auto... args) noexcept {
        const auto result = read<std::uint32_t>(function, args...);
        return {result.status, result.value != 0};
    }

    UniqueHandle<FretSessionHandle, detail::DestroySession> handle_;
};

// The pool lives in a stable allocation from the C++ standard allocator. Sessions retain it
// if their Context owner moves or goes out of scope. Keep allocator callbacks and their state
// alive until the last owner goes away, and row provider state alive for the session lifetime.
class Context {
public:
    Context() noexcept = default;
    Context(Context&&) noexcept = default;
    Context& operator=(Context&&) noexcept = default;
    explicit operator bool() const noexcept { return static_cast<bool>(state_); }

    static Result<Context> create(const FretContextDesc& desc = {}) noexcept {
        std::shared_ptr<detail::ContextState> state;
        try {
            state = std::make_shared<detail::ContextState>();
        } catch (const std::bad_alloc&) {
            return {Status::OutOfMemory, {}};
        }
        const auto status = static_cast<Status>(::fret_context_create(&state->pool, &desc, &state->handle));
        if (status != Status::Ok) {
            return {status, {}};
        }
        return {status, Context(std::move(state))};
    }

    Result<Session> create_session(const FretSessionDesc& desc = {}) noexcept {
        if (!state_) {
            return {Status::StaleHandle, {}};
        }
        FretSessionHandle handle{};
        const auto status = static_cast<Status>(::fret_session_create(&state_->pool, state_->handle, &desc, &handle));
        if (status != Status::Ok) {
            return {status, {}};
        }
        return {status, Session(handle, state_)};
    }

private:
    explicit Context(std::shared_ptr<detail::ContextState> state) noexcept : state_(std::move(state)) {}

    std::shared_ptr<detail::ContextState> state_;
};

} // namespace fret

#endif // FRET_HPP_INCLUDED
