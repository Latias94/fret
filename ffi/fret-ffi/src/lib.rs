//! Isolated C99 boundary for caller-owned Fret sessions.
//!
//! The C header specifies pointer lifetimes, queue handoff and allocator requirements.
//! All retained UI code above this boundary uses public safe Rust APIs.

#![deny(unsafe_op_in_unsafe_fn)]

pub mod abi;
mod arena;
pub mod packet;
mod session;
mod sync;
mod telemetry;
mod virtual_rows;

use std::{
    mem,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr::{self, NonNull},
};

use arena::{Allocator, Owned};
use fret_core::{
    ActiveInputDevice, InputEvent, NavDirection, PointerButton, PointerId, SeatId,
    input::PointerPhase,
};
use session::{AppAsset, Session, handle_id, split_handle};

pub use abi::*;
pub use fret_a11y;
pub use packet::*;
pub use sync::*;
pub use telemetry::*;
pub use virtual_rows::{FretVirtualIndexOfFn, FretVirtualKeyAtFn, FretVirtualWindowDesc};

const SESSION_COUNT: usize = 64;

#[repr(C)]
struct Pool {
    context: *mut Context,
    self_address: usize,
    last_generation: u32,
    context_generation: u32,
}

const _: () = assert!(mem::size_of::<Pool>() <= mem::size_of::<FretContextPool>());
const _: () = assert!(mem::align_of::<Pool>() <= mem::align_of::<FretContextPool>());

struct Context {
    allocator: Allocator,
    sessions: [Option<Slot>; SESSION_COUNT],
}

struct Slot {
    generation: u32,
    session: Owned<Session>,
}

impl Pool {
    fn issue(last: &mut u32) -> FretResult<u32> {
        *last = last.checked_add(1).ok_or(FRET_ERR_CAPACITY)?;
        Ok(*last)
    }

    fn validate_context(&self, handle: FretContextHandle) -> FretResult<()> {
        if self.context.is_null() || split_handle(handle.id)? != (self.context_generation, 0) {
            return Err(FRET_ERR_STALE_HANDLE);
        }
        Ok(())
    }
}

impl Context {
    fn index(&self, handle: FretSessionHandle) -> FretResult<usize> {
        let (generation, index) = split_handle(handle.id)?;
        if self
            .sessions
            .get(index)
            .and_then(Option::as_ref)
            .is_none_or(|slot| slot.generation != generation)
        {
            return Err(FRET_ERR_STALE_HANDLE);
        }
        Ok(index)
    }
}

unsafe fn root_pool<'a>(pool: *mut FretContextPool) -> FretResult<&'a mut Pool> {
    checked_ptr(pool)?;
    // SAFETY: FretContextPool reserves enough aligned storage for Pool and initially contains
    // all zeroes. Context and self address are written only by this crate.
    let root = unsafe { &mut *pool.cast::<Pool>() };
    if root.self_address != 0 && root.self_address != pool.addr() {
        return Err(FRET_ERR_INVALID_ARGUMENT);
    }
    Ok(root)
}

unsafe fn with_session<T>(
    pool: *mut FretContextPool,
    context: FretContextHandle,
    session: FretSessionHandle,
    run: impl FnOnce(&mut Session, &mut u32) -> FretResult<T>,
) -> FretResult<T> {
    // SAFETY: The caller supplies an exclusive live pool and arguments valid for this ABI call.
    let root = unsafe { root_pool(pool)? };
    root.validate_context(context)?;
    // SAFETY: A validated live context points to its uniquely owned allocation.
    let context = unsafe { &mut *root.context };
    let index = context.index(session)?;
    let slot = context.sessions[index]
        .as_mut()
        .ok_or(FRET_ERR_STALE_HANDLE)?;
    run(&mut slot.session, &mut root.last_generation)
}

fn status(run: impl FnOnce() -> FretResult<()>) -> FretStatus {
    match catch_unwind(AssertUnwindSafe(run)) {
        Ok(Ok(())) => FRET_OK,
        Ok(Err(error)) => error,
        Err(_) => FRET_ERR_PANIC,
    }
}

unsafe fn write_out<T>(out: *mut T, run: impl FnOnce() -> FretResult<T>) -> FretResult<()> {
    checked_ptr(out)?;
    // SAFETY: The caller provides initialized storage or a writable output slot for T.
    unsafe { out.write(run()?) };
    Ok(())
}

fn no_chain(chain: *const FretChainedStruct) -> FretResult<()> {
    if chain.is_null() {
        Ok(())
    } else {
        Err(FRET_ERR_UNSUPPORTED)
    }
}

unsafe fn session_limits(chain: *const FretChainedStruct) -> FretResult<FretSessionLimits> {
    if chain.is_null() {
        return Ok(FretSessionLimits::default());
    }
    // SAFETY: The caller promises a readable header and the type advertised by its s_type.
    let header = unsafe { descriptor(chain)? };
    if header.s_type != FRET_CHAIN_SESSION_LIMITS {
        return Err(FRET_ERR_UNSUPPORTED);
    }
    no_chain(header.next_in_chain)?;
    // SAFETY: The extension is readable as the known type selected by the validated header.
    unsafe { descriptor(chain.cast()) }
}

#[unsafe(no_mangle)]
pub extern "C" fn fret_abi_version() -> u32 {
    FRET_ABI_VERSION
}

/// Creates a context in caller-owned zeroed storage, or storage from a destroyed context.
///
/// # Safety
/// Provide an exclusive, stable pool, readable descriptor if nonnull, writable output, and
/// allocator callbacks that meet the lifetime and allocation contract in the C header.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fret_context_create(
    pool: *mut FretContextPool,
    desc: *const FretContextDesc,
    out: *mut FretContextHandle,
) -> FretStatus {
    status(|| {
        checked_ptr(out)?;
        // SAFETY: Both borrows are supplied by the caller and do not alias.
        let root = unsafe { root_pool(pool)? };
        if !root.context.is_null() {
            return Err(FRET_ERR_BUSY);
        }
        let desc = unsafe { descriptor(desc)? };
        no_chain(desc.next_in_chain)?;
        let allocator = Allocator::new(desc.allocator)?;
        let context = Owned::new(
            Context {
                allocator,
                sessions: std::array::from_fn(|_| None),
            },
            allocator,
        )?;
        let generation = Pool::issue(&mut root.last_generation)?;
        root.self_address = pool.addr();
        root.context_generation = generation;
        root.context = context.into_slot();
        // SAFETY: out points to writable, disjoint storage.
        unsafe {
            out.write(FretContextHandle {
                id: handle_id(generation, 0),
            })
        };
        Ok(())
    })
}

/// Destroys a context and all its sessions.
///
/// # Safety
/// Every telemetry producer for the context must be quiescent. The pool is exclusively borrowed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fret_context_destroy(
    pool: *mut FretContextPool,
    context: FretContextHandle,
) -> FretStatus {
    status(|| {
        // SAFETY: The caller exclusively borrows the pool through teardown.
        let root = unsafe { root_pool(pool)? };
        root.validate_context(context)?;
        let pointer = NonNull::new(mem::replace(&mut root.context, ptr::null_mut()))
            .ok_or(FRET_ERR_STALE_HANDLE)?;
        // SAFETY: The live slot was created by Owned with exactly this allocator.
        unsafe { drop(Owned::from_slot(pointer, pointer.as_ref().allocator)) };
        Ok(())
    })
}

/// Creates an independent retained surface with its own input and render state.
///
/// # Safety
/// Borrow the pool exclusively. Supply a readable descriptor chain and callback lifetimes
/// as described in the header, plus a writable output.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fret_session_create(
    pool: *mut FretContextPool,
    context: FretContextHandle,
    desc: *const FretSessionDesc,
    out: *mut FretSessionHandle,
) -> FretStatus {
    status(|| {
        checked_ptr(out)?;
        // SAFETY: The caller owns the pool borrow and descriptor lifetime.
        let root = unsafe { root_pool(pool)? };
        root.validate_context(context)?;
        let context = unsafe { &mut *root.context };
        let desc = unsafe { descriptor(desc)? };
        let limits = unsafe { session_limits(desc.next_in_chain)? };
        let index = context
            .sessions
            .iter()
            .position(Option::is_none)
            .ok_or(FRET_ERR_CAPACITY)?;
        let allocator = context.allocator;
        let session = Owned::new(Session::new(allocator, desc, limits)?, allocator)?;
        let generation = Pool::issue(&mut root.last_generation)?;
        context.sessions[index] = Some(Slot {
            generation,
            session,
        });
        // SAFETY: out was checked and is writable by contract.
        unsafe {
            out.write(FretSessionHandle {
                id: handle_id(generation, index),
            })
        };
        Ok(())
    })
}

/// Destroys a session and invalidates its node handles, actions and render packet.
///
/// # Safety
/// Its telemetry producer must be quiescent. The pool is exclusively borrowed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fret_session_destroy(
    pool: *mut FretContextPool,
    context: FretContextHandle,
    session: FretSessionHandle,
) -> FretStatus {
    status(|| {
        // SAFETY: The pool's external synchronization covers this call and the slot belongs to it.
        let root = unsafe { root_pool(pool)? };
        root.validate_context(context)?;
        let context = unsafe { &mut *root.context };
        let index = context.index(session)?;
        context.sessions[index] = None;
        Ok(())
    })
}

// Each exported operation performs handle validation before reading user inputs or writing
// output. The Safety text on the expanded functions is also reflected in the C header.
macro_rules! session_call {
    ($(#[$doc:meta])* fn $name:ident($($arg:ident : $ty:ty),*) |$s:ident, $gen:ident| $body:block) => {
        $(#[$doc])*
        #[doc = "\n# Safety\nBorrow the pool exclusively. Nonempty input ranges must be readable and"]
        #[doc = "output slots writable and disjoint from the pool and input ranges. See fret.h"]
        #[doc = "for the lifetime of any returned borrow."]
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $name(
            pool: *mut FretContextPool,
            context: FretContextHandle,
            session: FretSessionHandle,
            $($arg: $ty),*
        ) -> FretStatus {
            // SAFETY: The ABI caller guarantees exclusive handle resolution and pointer validity.
            status(|| unsafe { with_session(pool, context, session, |$s, $gen| $body) })
        }
    };
}

session_call! {
    /// Verifies an ABI v1 App bundle against the host schema hash and mounts its entry.
    fn fret_session_load_fretb(asset: *const FretAssetDesc) |s, _generation| {
        let FretAssetDesc { next_in_chain, bytes, entry_name, host_schema_hash, externs, actions } = descriptor(asset)?;
        no_chain(next_in_chain)?;
        if bytes.len > s.max_asset || entry_name.len > s.max_asset {
            return Err(FRET_ERR_CAPACITY);
        }
        let mut name_budget = s.max_asset;
        s.load(AppAsset {
            bytes: bytes.read()?,
            entry: entry_name.utf8()?,
            host_schema_hash,
            externs: &externs.read(&mut name_budget)?,
            actions: &actions.read(&mut name_budget)?,
        })
    }
}

session_call! {
    /// Unloads the current asset, revokes its edits, and invalidates its node handles.
    fn fret_session_unload_fretb() |s, _generation| {
        s.unload()
    }
}

session_call! {
    /// Checks a font and registers its bytes with this surface's font resolver.
    fn fret_session_register_font(font: FretBytes) |s, _generation| {
        s.register_font(font.read()?)
    }
}

session_call! {
    /// Advances a caller-timed retained frame and borrows its DrawList projection.
    fn fret_session_frame(desc: *const FretFrameDesc, out: *mut FretRenderPacket) |s, _generation| {
        write_out(out, || {
            let desc = descriptor(desc)?;
            no_chain(desc.next_in_chain)?;
            s.render(desc)
        })
    }
}

session_call! {
    /// Resolves an authored key to an occupant-checked node handle.
    fn fret_session_find_node(key: FretBytes, out: *mut FretNodeHandle) |s, generation| {
        write_out(out, || {
            let node = s.locate(key.utf8()?).ok_or(FRET_ERR_NOT_FOUND)?;
            s.expose(node, || Pool::issue(generation))
        })
    }
}

session_call! {
    /// Tests the latest presented geometry in surface-local logical pixels.
    fn fret_session_hit_test(x: f32, y: f32, out: *mut FretNodeHandle) |s, generation| {
        write_out(out, || {
            point(x, y)?;
            match s.hit([x, y]) {
                Some(node) => s.expose(node, || Pool::issue(generation)),
                None => Ok(FretNodeHandle::default()),
            }
        })
    }
}

session_call! {
    /// Routes the primary mouse pointer through the core and Base controllers.
    fn fret_session_pointer(phase: u32, x: f32, y: f32, dx: f32, dy: f32, consumed: *mut u32) |s, _generation| {
        write_out(consumed, || {
            point(x, y)?;
            point(dx, dy)?;
            let id = PointerId::Mouse;
            let phase = match phase {
                FRET_POINTER_MOVE => PointerPhase::Move([dx, dy]),
                FRET_POINTER_DOWN => PointerPhase::Down(PointerButton::Primary),
                FRET_POINTER_UP => PointerPhase::Up(PointerButton::Primary),
                FRET_POINTER_CANCEL => return s.input(InputEvent::PointerCancel { id }).map(u32::from),
                FRET_POINTER_LEAVE => return s.input(InputEvent::PointerLeave { id }).map(u32::from),
                _ => return Err(FRET_ERR_INVALID_ARGUMENT),
            };
            s.input(phase.at(id, [x, y])).map(u32::from)
        })
    }
}

session_call! {
    /// Routes a gamepad direction, confirm or cancel for the given seat.
    fn fret_session_navigate(direction: u32, seat: u32, consumed: *mut u32) |s, _generation| {
        write_out(consumed, || {
            let seat = SeatId(seat);
            let device = ActiveInputDevice::Gamepad;
            let direction = match direction {
                FRET_NAV_UP => NavDirection::Up,
                FRET_NAV_DOWN => NavDirection::Down,
                FRET_NAV_LEFT => NavDirection::Left,
                FRET_NAV_RIGHT => NavDirection::Right,
                FRET_NAV_CONFIRM => return s.input(InputEvent::Confirm { device, seat }).map(u32::from),
                FRET_NAV_CANCEL => return s.input(InputEvent::Cancel { device, seat }).map(u32::from),
                _ => return Err(FRET_ERR_INVALID_ARGUMENT),
            };
            s.input(InputEvent::Navigate { direction, device, seat }).map(u32::from)
        })
    }
}

session_call! {
    /// Routes committed text through the focused retained editor.
    fn fret_session_text(text: FretBytes, consumed: *mut u32) |s, _generation| {
        if text.len > s.max_asset { return Err(FRET_ERR_CAPACITY); }
        write_out(consumed, || s.input(InputEvent::TextCommit(text.utf8()?.into())).map(u32::from))
    }
}

session_call! {
    /// Moves logical focus to the live occupant of a node handle.
    fn fret_session_focus(node: FretNodeHandle) |s, _generation| {
        s.focus(node)
    }
}

session_call! {
    /// Cancels active edit leases and suspends input until the host explicitly resumes.
    fn fret_session_cancel_all(reason: u32) |s, _generation| {
        s.cancel(reason)
    }
}

session_call! {
    /// Re-enables input after cancellation and platform preemption.
    fn fret_session_resume() |s, _generation| {
        s.resume()
    }
}

session_call! {
    /// Queues a public text announcement for console or offline TTS.
    fn fret_session_announce(text: FretBytes, priority: u32) |s, _generation| {
        if text.len > s.max_asset { return Err(FRET_ERR_CAPACITY); }
        s.announce(text.utf8()?, priority)
    }
}

session_call! {
    /// Drains public focus and announcement text in borrowed form.
    fn fret_session_pull_a11y(out: *mut FretA11yAlerts) |s, _generation| {
        write_out(out, || s.a11y())
    }
}

session_call! {
    /// Borrows the session's queue for its designated real-time producer.
    fn fret_session_telemetry(out: *mut *const FretTelemetryIngress) |s, _generation| {
        write_out(out, || Ok(s.ingress.as_ptr().cast_const()))
    }
}

session_call! {
    /// Gives a telemetry lane ownership of one retained node's logical translation.
    fn fret_session_bind_telemetry(lane: u32, node: FretNodeHandle) |s, _generation| {
        s.bind_telemetry(lane, node)
    }
}

session_call! {
    /// Consumes the latest telemetry sample without entering layout or painting.
    fn fret_session_tick_telemetry(changed_mask: *mut u32) |s, _generation| {
        write_out(changed_mask, || Ok(s.tick_telemetry()))
    }
}

session_call! {
    /// Borrows a bounded window of virtual rows directly from the host provider.
    fn fret_session_pull_virtual_rows(first: u64, count: u32, out: *mut FretVirtualRows) |s, _generation| {
        write_out(out, || s.pull_rows(first, count))
    }
}

session_call! {
    /// Stages a bounded provider window for a retained virtual adapter.
    fn fret_session_set_virtual_window(desc: *const FretVirtualWindowDesc) |s, _generation| {
        s.set_virtual_window(descriptor(desc)?)
    }
}

session_call! {
    /// Interns a path or stable UTF-8 string for use in later patch tapes.
    fn fret_session_intern(text: FretBytes, out: *mut FretSymbolId) |s, _generation| {
        write_out(out, || {
            if text.len > s.max_asset { return Err(FRET_ERR_CAPACITY); }
            s.symbols.insert(text.utf8()?)
        })
    }
}

session_call! {
    /// Applies validated little-endian TLV host writes, with one result per record.
    fn fret_session_apply_patch(tape: FretBytes) |s, _generation| {
        if tape.len > s.max_asset { return Err(FRET_ERR_CAPACITY); }
        s.patch(tape.read()?)
    }
}

session_call! {
    /// Borrows newly delivered actions and drains their frame tape.
    fn fret_session_take_actions(out: *mut FretActionFrame) |s, _generation| {
        write_out(out, || Ok(s.actions.take()))
    }
}

session_call! {
    /// Acknowledges a controller commit using host readback or a public rejection message.
    fn fret_session_settle_edit(transaction: u64, accepted: u32, message: FretBytes) |s, _generation| {
        if accepted > 1 { return Err(FRET_ERR_INVALID_ARGUMENT); }
        if message.len > s.max_asset { return Err(FRET_ERR_CAPACITY); }
        s.settle(transaction, accepted != 0, message.utf8()?)
    }
}

fn point(x: f32, y: f32) -> FretResult<()> {
    if x.is_finite() && y.is_finite() {
        Ok(())
    } else {
        Err(FRET_ERR_INVALID_ARGUMENT)
    }
}
