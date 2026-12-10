use std::{
    alloc::{self, Layout},
    ffi::c_void,
    ptr,
    sync::atomic::{AtomicBool, Ordering},
    thread,
};

use fret_compiler::{CompileOptions, MemoryPackageFs, compile_package};
use fret_ffi::*;

const SOURCE: &str = r#"@fret(1)
extern title: String = "host.title"
action probe(String) = "test.probe"
action exact(u64) = "test.exact"
action empty() = "test.empty"
action nullable(String?) = "test.nullable"

export component Main() {
    out ready: Bool = true
    col {
        button &target(w: 40px, h: 25px, bg: #38afca, a11y_label: "Telemetry target") {
            on click => {
                emit probe(title)
                emit exact(18446744073709551615u64)
                emit empty()
                emit nullable(null)
            }
        }
    }
}
"#;

const EDIT_SOURCE: &str = r#"@fret(1)
extern amount: Number? = "host.amount"

component Scrub(inout! value: Number?) wraps headless::DragNumber {
    row(
        value <=> value,
        allow_empty: true,
        relative: true,
        soft_min: -100,
        soft_max: 100,
        step: 1,
        drag_speed: 1,
    ) {
        row(w: 120px, h: 25px, bg: #dae5f2) as part handle
        text_input(w: 120px, h: 25px) as part input
    }
}

export component Main() {
    col {
        button &target(w: 40px, h: 25px, bg: #38afca, a11y_label: "Telemetry target")
        Scrub(value <=> amount)
    }
}
"#;

struct Asset {
    bytes: Vec<u8>,
    host_schema_hash: [u8; 16],
    externs: Vec<FretBytes>,
    actions: Vec<FretBytes>,
}

impl Asset {
    fn compile() -> Self {
        Self::compile_source(
            SOURCE,
            &["host.title"],
            &["test.probe", "test.exact", "test.empty", "test.nullable"],
        )
    }

    fn compile_source(source: &str, externs: &[&'static str], actions: &[&'static str]) -> Self {
        let mut fs = MemoryPackageFs::new();
        fs.insert_text(
            "fret.toml",
            "[package]\nname = 'ffi_test'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n",
        );
        fs.insert_text("src/main.fret", source);
        let output = compile_package(&fs, "", None, &CompileOptions::default());
        Self {
            bytes: output
                .fretb
                .unwrap_or_else(|| panic!("{:#?}", output.diagnostics)),
            host_schema_hash: output.abi_snapshot.unwrap().host_schema_hash,
            externs: externs.iter().map(|name| text(name)).collect(),
            actions: actions.iter().map(|name| text(name)).collect(),
        }
    }

    fn desc(&self) -> FretAssetDesc {
        FretAssetDesc {
            bytes: FretBytes::of(&self.bytes),
            host_schema_hash: self.host_schema_hash,
            externs: FretNameList {
                names: self.externs.as_ptr(),
                count: self.externs.len(),
            },
            actions: FretNameList {
                names: self.actions.as_ptr(),
                count: self.actions.len(),
            },
            ..Default::default()
        }
    }
}

struct Host {
    pool: Box<FretContextPool>,
    context: FretContextHandle,
    session: FretSessionHandle,
}

impl Host {
    fn new(desc: FretSessionDesc) -> Self {
        let mut pool = Box::<FretContextPool>::default();
        let mut context = FretContextHandle::default();
        let mut session = FretSessionHandle::default();
        // SAFETY: Calls use the same stable pool, readable descriptors and exclusive outputs.
        unsafe {
            assert_eq!(
                fret_context_create(&mut *pool, ptr::null(), &mut context),
                FRET_OK
            );
            assert_eq!(
                fret_session_create(&mut *pool, context, &desc, &mut session),
                FRET_OK
            );
        }
        Self {
            pool,
            context,
            session,
        }
    }

    fn load(&mut self, asset: &Asset) -> FretStatus {
        self.load_desc(&asset.desc())
    }

    fn load_desc(&mut self, desc: &FretAssetDesc) -> FretStatus {
        unsafe { fret_session_load_fretb(&mut *self.pool, self.context, self.session, desc) }
    }

    fn frame(&mut self) -> FretRenderPacket {
        let mut packet = FretRenderPacket::default();
        unsafe {
            assert_eq!(
                fret_session_frame(
                    &mut *self.pool,
                    self.context,
                    self.session,
                    ptr::null(),
                    &mut packet
                ),
                FRET_OK
            );
        }
        packet
    }

    fn find(&mut self, key: &str) -> FretNodeHandle {
        let mut node = FretNodeHandle::default();
        unsafe {
            assert_eq!(
                fret_session_find_node(
                    &mut *self.pool,
                    self.context,
                    self.session,
                    text(key),
                    &mut node
                ),
                FRET_OK,
                "expected a live node for {key:?}"
            );
        }
        node
    }

    fn hit(&mut self, x: f32, y: f32) -> FretNodeHandle {
        let mut node = FretNodeHandle::default();
        unsafe {
            assert_eq!(
                fret_session_hit_test(&mut *self.pool, self.context, self.session, x, y, &mut node),
                FRET_OK
            );
        }
        node
    }

    fn ingress(&mut self) -> *const FretTelemetryIngress {
        let mut ingress = ptr::null();
        unsafe {
            assert_eq!(
                fret_session_telemetry(&mut *self.pool, self.context, self.session, &mut ingress),
                FRET_OK
            );
        }
        ingress
    }

    fn bind(&mut self, node: FretNodeHandle) {
        unsafe {
            assert_eq!(
                fret_session_bind_telemetry(&mut *self.pool, self.context, self.session, 0, node),
                FRET_OK
            );
        }
    }

    fn tick(&mut self) -> u32 {
        let mut mask = 0;
        unsafe {
            assert_eq!(
                fret_session_tick_telemetry(&mut *self.pool, self.context, self.session, &mut mask),
                FRET_OK
            );
        }
        mask
    }

    fn intern(&mut self, s: &str) -> FretSymbolId {
        let mut id = FretSymbolId::default();
        unsafe {
            assert_eq!(
                fret_session_intern(
                    &mut *self.pool,
                    self.context,
                    self.session,
                    text(s),
                    &mut id
                ),
                FRET_OK
            );
        }
        id
    }

    fn patch(&mut self, tape: &[u8]) -> FretStatus {
        unsafe {
            fret_session_apply_patch(
                &mut *self.pool,
                self.context,
                self.session,
                FretBytes::of(tape),
            )
        }
    }

    fn pointer(&mut self, phase: u32, x: f32, y: f32, dx: f32) -> FretStatus {
        let mut consumed = 0;
        unsafe {
            fret_session_pointer(
                &mut *self.pool,
                self.context,
                self.session,
                phase,
                x,
                y,
                dx,
                0.0,
                &mut consumed,
            )
        }
    }

    fn actions(&mut self) -> (Vec<FretActionPod>, Vec<u8>) {
        let mut frame = FretActionFrame::default();
        unsafe {
            assert_eq!(
                fret_session_take_actions(&mut *self.pool, self.context, self.session, &mut frame),
                FRET_OK
            );
            let list = if frame.count == 0 {
                Vec::new()
            } else {
                std::slice::from_raw_parts(frame.actions, frame.count).to_vec()
            };
            (list, frame.action_str_tape.read().unwrap().to_vec())
        }
    }

    fn alerts(&mut self) -> Vec<(u32, String)> {
        let mut alerts = FretA11yAlerts::default();
        unsafe {
            assert_eq!(
                fret_session_pull_a11y(&mut *self.pool, self.context, self.session, &mut alerts),
                FRET_OK
            );
            if alerts.count == 0 {
                return Vec::new();
            }
            std::slice::from_raw_parts(alerts.alerts, alerts.count)
                .iter()
                .map(|alert| {
                    (
                        alert.kind,
                        String::from_utf8(alert.text.read().unwrap().to_vec()).unwrap(),
                    )
                })
                .collect()
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        // SAFETY: A producer is always joined before Host leaves scope.
        unsafe { assert_eq!(fret_context_destroy(&mut *self.pool, self.context), FRET_OK) };
    }
}

fn text(s: &str) -> FretBytes {
    FretBytes::of(s.as_bytes())
}

fn bytes(tape: &[u8], range: FretTapeRange) -> &[u8] {
    let start = range.offset as usize;
    &tape[start..start + range.len as usize]
}

fn record(tape: &mut Vec<u8>, kind: u16, path: FretSymbolId, value: &[u8]) {
    tape.extend_from_slice(&kind.to_le_bytes());
    tape.extend_from_slice(&0u16.to_le_bytes());
    tape.extend_from_slice(&(4 + value.len() as u32).to_le_bytes());
    tape.extend_from_slice(&path.id.to_le_bytes());
    tape.extend_from_slice(value);
}

unsafe fn sample(ingress: *const FretTelemetryIngress, x: f32, y: f32) -> FretStatus {
    let mut write = ptr::null_mut();
    // SAFETY: The single producer owns both calls and initializes every lane while reserved.
    unsafe {
        let status = fret_telemetry_begin_write(ingress, &mut write);
        if status != FRET_OK {
            return status;
        }
        let mut frame = FretTelemetryBuffer::default();
        frame.translation[0] = [x, y];
        write.write(frame);
        fret_telemetry_publish(ingress)
    }
}

#[test]
fn default_chains_and_generational_reuse() {
    let mut host = Host::new(FretSessionDesc::default());
    assert_eq!(fret_abi_version(), FRET_ABI_VERSION);
    assert_eq!(host.frame().target_extent, [640, 480]);
    let ext = FretSessionLimits {
        chain: FretChainedStruct {
            s_type: FRET_CHAIN_SESSION_LIMITS,
            next_in_chain: ptr::null(),
        },
        max_asset_bytes: 8,
        max_virtual_rows: 2,
    };
    let desc = FretSessionDesc {
        next_in_chain: &ext.chain,
        ..Default::default()
    };
    let old_session = host.session;
    let old_context = host.context;
    unsafe {
        assert_eq!(
            fret_session_destroy(&mut *host.pool, host.context, old_session),
            FRET_OK
        );
        assert_eq!(
            fret_session_destroy(&mut *host.pool, host.context, old_session),
            FRET_ERR_STALE_HANDLE
        );
        assert_eq!(
            fret_session_create(&mut *host.pool, host.context, &desc, &mut host.session),
            FRET_OK
        );
        assert_eq!(old_session.id as u32, host.session.id as u32);
        assert_ne!(old_session, host.session);
        let asset = FretAssetDesc {
            bytes: FretBytes::of(&[0; 9]),
            ..Default::default()
        };
        assert_eq!(
            fret_session_load_fretb(&mut *host.pool, host.context, host.session, &asset),
            FRET_ERR_CAPACITY
        );
        let mut packet = FretRenderPacket::default();
        assert_eq!(
            fret_session_frame(
                &mut *host.pool,
                host.context,
                old_session,
                ptr::null(),
                &mut packet
            ),
            FRET_ERR_STALE_HANDLE
        );
        assert_eq!(
            fret_session_frame(
                &mut *host.pool,
                host.context,
                FretSessionHandle::default(),
                ptr::null(),
                &mut packet
            ),
            FRET_ERR_STALE_HANDLE
        );
        let unknown = FretChainedStruct {
            s_type: 123,
            next_in_chain: ptr::null(),
        };
        let bad = FretFrameDesc {
            next_in_chain: &unknown,
            ..Default::default()
        };
        assert_eq!(
            fret_session_frame(
                &mut *host.pool,
                host.context,
                host.session,
                &bad,
                &mut packet
            ),
            FRET_ERR_UNSUPPORTED
        );
        assert_eq!(fret_context_destroy(&mut *host.pool, host.context), FRET_OK);
        assert_eq!(
            fret_context_create(&mut *host.pool, ptr::null(), &mut host.context),
            FRET_OK
        );
        assert_ne!(old_context, host.context);
        assert_eq!(
            fret_session_create(&mut *host.pool, old_context, ptr::null(), &mut host.session),
            FRET_ERR_STALE_HANDLE
        );
        assert_eq!(
            fret_session_create(
                &mut *host.pool,
                host.context,
                ptr::null(),
                &mut host.session
            ),
            FRET_OK
        );
        assert_eq!(
            fret_session_frame(
                &mut *host.pool,
                host.context,
                old_session,
                ptr::null(),
                &mut packet
            ),
            FRET_ERR_STALE_HANDLE
        );
    }
}

#[test]
fn unloading_a_mount_retires_its_node_handles_after_remount() {
    let mut host = Host::new(FretSessionDesc::default());
    let asset = Asset::compile();
    assert_eq!(host.load(&asset), FRET_OK);
    host.frame();
    let old_node = host.find("target");
    // SAFETY: The pool is exclusive and there is no outstanding telemetry producer.
    unsafe {
        assert_eq!(
            fret_session_unload_fretb(&mut *host.pool, host.context, host.session),
            FRET_OK
        );
        assert_eq!(
            fret_session_unload_fretb(&mut *host.pool, host.context, host.session),
            FRET_ERR_NOT_FOUND
        );
        assert_eq!(
            fret_session_bind_telemetry(&mut *host.pool, host.context, host.session, 0, old_node),
            FRET_ERR_STALE_HANDLE
        );
        assert_eq!(
            fret_session_focus(&mut *host.pool, host.context, host.session, old_node),
            FRET_ERR_STALE_HANDLE
        );
    }
    assert_eq!(host.load(&asset), FRET_OK);
    assert_eq!(
        host.pointer(FRET_POINTER_DOWN, 10.0, 10.0, 0.0),
        FRET_ERR_BUSY
    );
    host.frame();
    let new_node = host.find("target");
    assert_eq!(old_node.id as u32, new_node.id as u32);
    assert_ne!(old_node, new_node);
    // SAFETY: Both lookups use the same exclusive pool and live session.
    unsafe {
        assert_eq!(
            fret_session_resume(&mut *host.pool, host.context, host.session),
            FRET_OK
        );
        assert_eq!(
            fret_session_focus(&mut *host.pool, host.context, host.session, old_node),
            FRET_ERR_STALE_HANDLE
        );
        assert_eq!(
            fret_session_focus(&mut *host.pool, host.context, host.session, new_node),
            FRET_OK
        );
    }
}

#[test]
fn v1_load_checks_the_entry_port_hash_and_uses_the_host_direction() {
    let asset = Asset::compile();
    let changed = Asset::compile_source(
        &SOURCE.replace("    out ready: Bool = true\n", ""),
        &["host.title"],
        &["test.probe", "test.exact", "test.empty", "test.nullable"],
    );
    assert_ne!(asset.host_schema_hash, changed.host_schema_hash);
    let mut host = Host::new(FretSessionDesc {
        direction: FRET_DIRECTION_RTL,
        ..Default::default()
    });
    assert_eq!(
        host.load_desc(&FretAssetDesc {
            host_schema_hash: changed.host_schema_hash,
            ..asset.desc()
        }),
        FRET_ERR_ASSET
    );
    let mut mismatched_bus = changed.bytes;
    mismatched_bus[16..32].copy_from_slice(&asset.host_schema_hash);
    let digest = fret_loader::blake3_128_domain(
        fret_loader::DOMAIN_CONTENT,
        &mismatched_bus[..48],
        &mismatched_bus[fret_loader::FRETB_HEADER_LEN..],
    );
    mismatched_bus[48..64].copy_from_slice(&digest);
    assert_eq!(
        host.load_desc(&FretAssetDesc {
            bytes: FretBytes::of(&mismatched_bus),
            ..asset.desc()
        }),
        FRET_ERR_ASSET
    );
    let mut wrong_revision = asset.bytes.clone();
    wrong_revision[6] = 0;
    assert_eq!(
        host.load_desc(&FretAssetDesc {
            bytes: FretBytes::of(&wrong_revision),
            ..asset.desc()
        }),
        FRET_ERR_ASSET
    );
    assert_eq!(host.load(&asset), FRET_OK);
    host.frame();
    let target = host.find("target");
    assert_eq!(host.hit(630.0, 10.0), target);
    assert_ne!(host.hit(10.0, 10.0), target);
}

#[test]
fn two_cases_of_thirty_two_isolated_sessions() {
    let mut one_pool = Host::new(FretSessionDesc::default());
    let handles: Vec<_> = (0..32)
        .map(|n| {
            let mut handle = FretSessionHandle::default();
            let desc = FretSessionDesc {
                width: 128.0 + n as f32,
                height: 100.0,
                ..Default::default()
            };
            unsafe {
                assert_eq!(
                    fret_session_create(&mut *one_pool.pool, one_pool.context, &desc, &mut handle),
                    FRET_OK
                );
            }
            handle
        })
        .collect();
    for (n, handle) in handles.into_iter().enumerate().rev() {
        let mut packet = FretRenderPacket::default();
        unsafe {
            assert_eq!(
                fret_session_frame(
                    &mut *one_pool.pool,
                    one_pool.context,
                    handle,
                    ptr::null(),
                    &mut packet
                ),
                FRET_OK
            );
        }
        assert_eq!(packet.target_extent, [128 + n as u32, 100]);
    }
    let ready = std::sync::Barrier::new(32);
    thread::scope(|threads| {
        for n in 0..32 {
            let ready = &ready;
            threads.spawn(move || {
                let mut host = Host::new(FretSessionDesc {
                    width: 128.0 + n as f32,
                    height: 100.0,
                    ..Default::default()
                });
                ready.wait();
                assert_eq!(host.frame().target_extent, [128 + n, 100]);
                assert!(host.actions().0.is_empty());
            });
        }
    });
}

#[derive(Default)]
struct Allocations {
    allocate: usize,
    reallocate: usize,
    free: usize,
    live_bytes: usize,
    reject_growth: bool,
}

unsafe extern "C" fn tracked_allocate(
    state: *mut c_void,
    size: usize,
    align: usize,
) -> *mut c_void {
    let state = unsafe { &mut *state.cast::<Allocations>() };
    let result = unsafe { alloc::alloc(Layout::from_size_align(size, align).unwrap()) };
    if !result.is_null() {
        state.allocate += 1;
        state.live_bytes += size;
    }
    result.cast()
}

unsafe extern "C" fn tracked_grow(
    state: *mut c_void,
    p: *mut c_void,
    old: usize,
    new: usize,
    align: usize,
) -> *mut c_void {
    let state = unsafe { &mut *state.cast::<Allocations>() };
    if state.reject_growth {
        return ptr::null_mut();
    }
    let result =
        unsafe { alloc::realloc(p.cast(), Layout::from_size_align(old, align).unwrap(), new) };
    if !result.is_null() {
        state.reallocate += 1;
        state.live_bytes += new - old;
    }
    result.cast()
}

unsafe extern "C" fn tracked_free(state: *mut c_void, p: *mut c_void, size: usize, align: usize) {
    let state = unsafe { &mut *state.cast::<Allocations>() };
    state.free += 1;
    state.live_bytes -= size;
    unsafe { alloc::dealloc(p.cast(), Layout::from_size_align(size, align).unwrap()) };
}

#[test]
fn allocator_owns_boundary_storage_and_failed_realloc_keeps_live_symbols() {
    let mut tracked = Allocations::default();
    let mut pool = FretContextPool::default();
    let mut context = FretContextHandle::default();
    let mut session = FretSessionHandle::default();
    let mut symbol = FretSymbolId::default();
    let allocator = FretAllocator {
        alloc_fn: Some(tracked_allocate),
        realloc_fn: Some(tracked_grow),
        free_fn: Some(tracked_free),
        user_data: ptr::from_mut(&mut tracked).cast(),
    };
    let desc = FretContextDesc {
        allocator,
        ..Default::default()
    };
    unsafe {
        let incomplete = FretContextDesc {
            allocator: FretAllocator {
                free_fn: None,
                ..allocator
            },
            ..Default::default()
        };
        assert_eq!(
            fret_context_create(&mut pool, &incomplete, &mut context),
            FRET_ERR_INVALID_ARGUMENT
        );
        assert_eq!(fret_context_create(&mut pool, &desc, &mut context), FRET_OK);
        assert_eq!(
            fret_session_create(&mut pool, context, ptr::null(), &mut session),
            FRET_OK
        );
        assert_eq!(
            fret_session_intern(&mut pool, context, session, text("first"), &mut symbol),
            FRET_OK
        );
        assert_eq!(symbol.id, 1);
        tracked.reject_growth = true;
        assert_eq!(
            fret_session_intern(
                &mut pool,
                context,
                session,
                text("abcdefghijklmnop"),
                &mut symbol
            ),
            FRET_ERR_OUT_OF_MEMORY
        );
        assert_eq!(
            fret_session_intern(&mut pool, context, session, text("first"), &mut symbol),
            FRET_OK
        );
        assert_eq!(symbol.id, 1);
        tracked.reject_growth = false;
        assert_eq!(
            fret_session_intern(
                &mut pool,
                context,
                session,
                text("abcdefghijklmnop"),
                &mut symbol
            ),
            FRET_OK
        );
        assert_eq!(symbol.id, 2);
        assert_eq!(fret_context_destroy(&mut pool, context), FRET_OK);
    }
    assert!(tracked.reallocate > 0);
    assert!(tracked.allocate >= 6);
    assert_eq!(tracked.allocate, tracked.free);
    assert_eq!(tracked.live_bytes, 0);
}

#[test]
fn ring_is_bounded_and_zero_allocation_ticks_keep_hit_geometry_current() {
    let mut host = Host::new(FretSessionDesc::default());
    assert_eq!(host.load(&Asset::compile()), FRET_OK);
    host.frame();
    let target = host.find("target");
    assert_eq!(host.hit(10.0, 10.0), target);
    host.bind(target);
    let ingress = host.ingress();
    unsafe {
        let mut slot = ptr::null_mut();
        assert_eq!(fret_telemetry_begin_write(ingress, &mut slot), FRET_OK);
        assert_eq!(slot.addr() % 64, 0);
        assert_eq!(
            fret_telemetry_begin_write(ingress, &mut slot),
            FRET_ERR_BUSY
        );
        assert_eq!(fret_telemetry_discard(ingress), FRET_OK);
        assert_eq!(fret_telemetry_publish(ingress), FRET_ERR_INVALID_ARGUMENT);
        for n in 0..FRET_TELEMETRY_CAPACITY {
            assert_eq!(sample(ingress, n as f32, 0.0), FRET_OK);
        }
        assert_eq!(sample(ingress, 90.0, 0.0), FRET_ERR_CAPACITY);
        assert_eq!(host.tick(), 1);
        assert_eq!(host.hit(72.0, 10.0), target);
        assert_ne!(host.hit(10.0, 10.0), target);
        assert_eq!(sample(ingress, 63.03, 0.0), FRET_OK);
        assert_eq!(host.tick(), 0);
        let measured = allocation_counter::measure(|| {
            for step in 0..256 {
                assert_eq!(sample(ingress, 65.0 + step as f32 % 16.0, 0.0), FRET_OK);
                assert_eq!(host.tick(), 1);
            }
            assert_eq!(sample(ingress, 80.0, 0.0), FRET_OK);
            assert_eq!(host.tick(), 0);
        });
        assert_eq!(measured.bytes_total, 0, "{measured:?}");
    }
}

#[test]
fn spsc_publication_crosses_threads_and_wraps_in_order() {
    let mut host = Host::new(FretSessionDesc::default());
    assert_eq!(host.load(&Asset::compile()), FRET_OK);
    host.frame();
    let target = host.find("target");
    host.bind(target);
    let ingress = unsafe { &*host.ingress() };
    let done = AtomicBool::new(false);
    thread::scope(|scope| {
        scope.spawn(|| {
            for step in 0..4_096 {
                loop {
                    match unsafe { sample(ingress, 48.0 + (step % 128) as f32, 0.0) } {
                        FRET_OK => break,
                        FRET_ERR_CAPACITY => thread::yield_now(),
                        other => panic!("producer returned {other}"),
                    }
                }
            }
            done.store(true, Ordering::Release);
        });
        while !done.load(Ordering::Acquire) {
            host.tick();
        }
        host.tick();
    });
    assert_eq!(host.hit(184.0, 10.0), target);
    assert_ne!(host.hit(58.0, 10.0), target);
}

struct RowSource {
    rows: [FretVirtualRow; 3],
    last: Option<(u64, u32)>,
}

unsafe extern "C" fn pull_rows(
    state: *mut c_void,
    first: u64,
    count: u32,
    out: *mut FretVirtualRows,
) -> FretStatus {
    let state = unsafe { &mut *state.cast::<RowSource>() };
    state.last = Some((first, count));
    let rows = &state.rows[first as usize..][..count as usize];
    unsafe {
        out.write(FretVirtualRows {
            rows: rows.as_ptr(),
            count,
            reserved: 0,
        })
    };
    FRET_OK
}

#[test]
fn virtual_pull_borrows_only_the_bounded_window() {
    let mut source = RowSource {
        rows: std::array::from_fn(|index| FretVirtualRow {
            key: 100 + index as u64,
            label: text("row"),
        }),
        last: None,
    };
    let mut host = Host::new(FretSessionDesc {
        rows: FretVirtualSource {
            pull_fn: Some(pull_rows),
            user_data: ptr::from_mut(&mut source).cast(),
            count: 3,
        },
        ..Default::default()
    });
    let mut view = FretVirtualRows::default();
    unsafe {
        assert_eq!(
            fret_session_pull_virtual_rows(
                &mut *host.pool,
                host.context,
                host.session,
                1,
                400,
                &mut view
            ),
            FRET_OK
        );
        assert_eq!(source.last, Some((1, 2)));
        assert_eq!(view.rows, source.rows.as_ptr().add(1));
        assert_eq!(view.count, 2);
        assert_eq!(
            fret_session_pull_virtual_rows(
                &mut *host.pool,
                host.context,
                host.session,
                u64::MAX,
                1,
                &mut view
            ),
            FRET_OK
        );
    }
    assert!(view.rows.is_null());
    assert_eq!(source.last, Some((1, 2)));
}

#[test]
fn virtual_window_reconciles_retained_rows_through_the_abi() {
    let asset = Asset::compile_source(
        r#"@fret(1)
extern readonly rows: VirtualAdapter<String>
export component Main() {
    col(w: 120px, h: 80px) {
        for row, _index in @virtual(rows, extent: 20px, capacity: 2, overscan: 0) {
            text(row, key: row, w: 120px, h: 20px)
        }
    }
}"#,
        &[],
        &[],
    );
    let labels = ["first", "second", "third"];
    let mut source = RowSource {
        rows: std::array::from_fn(|index| FretVirtualRow {
            key: index as u64,
            label: text(labels[index]),
        }),
        last: None,
    };
    let mut host = Host::new(FretSessionDesc {
        rows: FretVirtualSource {
            pull_fn: Some(pull_rows),
            user_data: ptr::from_mut(&mut source).cast(),
            count: 3,
        },
        ..Default::default()
    });
    let first = FretVirtualWindowDesc {
        adapter_id: text("rows"),
        generation: 1,
        revision: 1,
        visible_count: 2,
        row_height: 20.0,
        ..Default::default()
    };
    let stage = |host: &mut Host, desc: &FretVirtualWindowDesc| unsafe {
        fret_session_set_virtual_window(&mut *host.pool, host.context, host.session, desc)
    };
    assert_eq!(stage(&mut host, &first), FRET_OK);
    assert_eq!(stage(&mut host, &first), FRET_ERR_STALE_HANDLE);
    let wrong_entry = FretAssetDesc {
        entry_name: text("Missing"),
        ..asset.desc()
    };
    assert_eq!(host.load_desc(&wrong_entry), FRET_ERR_ASSET);
    assert_eq!(host.load(&asset), FRET_OK);
    host.frame();
    let old = host.find("first");
    let stable = host.find("second");
    assert_eq!(source.last, Some((0, 2)));

    let second = FretVirtualWindowDesc {
        first: 1,
        revision: 2,
        ..first
    };
    assert_eq!(stage(&mut host, &second), FRET_OK);
    assert_eq!(stage(&mut host, &first), FRET_ERR_STALE_HANDLE);
    host.frame();
    assert_eq!(host.find("second"), stable);
    assert_ne!(host.find("third"), old);
    assert_eq!(
        unsafe { fret_session_focus(&mut *host.pool, host.context, host.session, old) },
        FRET_ERR_STALE_HANDLE
    );
}

#[test]
fn three_string_tiers_and_action_payloads_round_trip() {
    let mut host = Host::new(FretSessionDesc::default());
    assert_eq!(host.load(&Asset::compile()), FRET_OK);
    let path = host.intern("host.title");
    let symbol = host.intern("symbol");
    assert_eq!(host.intern("symbol"), symbol);
    let mut formatted = [0u8; 12];
    formatted[0] = FRET_PATCH_F64 as u8;
    formatted[1] = 2;
    formatted[4..].copy_from_slice(&17.25f64.to_bits().to_le_bytes());
    let symbol_wire = symbol.id.to_le_bytes();
    for (kind, body, expected) in [
        (FRET_PATCH_SYMBOL, &symbol_wire[..], "symbol"),
        (FRET_PATCH_FORMAT_SCALAR, &formatted[..], "17.25"),
        (FRET_PATCH_UTF8, "測試".as_bytes(), "測試"),
        (FRET_PATCH_UTF8, "測試".as_bytes(), "測試"),
    ] {
        let mut tape = Vec::new();
        record(&mut tape, kind, path, body);
        assert_eq!(host.patch(&tape), FRET_OK);
        host.frame();
        assert_eq!(host.pointer(FRET_POINTER_DOWN, 10.0, 10.0, 0.0), FRET_OK);
        assert_eq!(host.pointer(FRET_POINTER_UP, 10.0, 10.0, 0.0), FRET_OK);
        let (items, tape) = host.actions();
        let receipt = items
            .iter()
            .find(|action| action.kind == FRET_ACTION_PATCH_RESULT)
            .unwrap();
        assert_eq!(receipt.status, FRET_OK);
        let actions: Vec<_> = items
            .iter()
            .filter(|action| action.kind == FRET_ACTION_TRIGGER)
            .collect();
        assert_eq!(actions.len(), 4, "{items:?}");
        assert_eq!(bytes(&tape, actions[0].name), b"test.probe");
        assert_eq!(actions[0].payload.kind, FRET_VALUE_UTF8);
        assert_eq!(bytes(&tape, actions[0].payload.bytes), expected.as_bytes());
        assert_eq!(actions[1].payload.kind, FRET_VALUE_U64);
        assert_eq!(actions[1].payload.bits, u64::MAX);
        assert_eq!(actions[2].payload.kind, FRET_VALUE_ABSENT);
        assert_eq!(actions[3].payload.kind, FRET_VALUE_NULL);
        assert!(host.actions().0.is_empty());
    }
    let mut malformed = Vec::new();
    record(&mut malformed, FRET_PATCH_UTF8, path, b"valid prefix");
    record(&mut malformed, FRET_PATCH_UTF8, path, &[0xff]);
    assert_eq!(host.patch(&malformed), FRET_ERR_INVALID_ARGUMENT);
    assert!(host.actions().0.is_empty());
    let mut rejected = Vec::new();
    record(
        &mut rejected,
        FRET_PATCH_F64,
        path,
        &1.0f64.to_bits().to_le_bytes(),
    );
    assert_eq!(host.patch(&rejected), FRET_OK);
    assert_eq!(host.actions().0[0].status, FRET_ERR_REJECTED);

    let mut unchanged = Vec::new();
    record(&mut unchanged, FRET_PATCH_UTF8, path, "測試".as_bytes());
    let mut frame = FretActionFrame::default();
    let measured = allocation_counter::measure(|| {
        for _ in 0..256 {
            assert_eq!(host.patch(&unchanged), FRET_OK);
            // SAFETY: The returned frame is read before the next mutating call on this pool.
            unsafe {
                assert_eq!(
                    fret_session_take_actions(
                        &mut *host.pool,
                        host.context,
                        host.session,
                        &mut frame
                    ),
                    FRET_OK
                );
                assert_eq!(frame.count, 1);
                assert_eq!((*frame.actions).status, FRET_OK);
            }
        }
    });
    assert_eq!(measured.bytes_total, 0, "{measured:?}");
}

#[test]
fn relative_edits_match_native_publication_and_allow_host_rejection() {
    use fret_base::BaseRuntime;
    use fret_core::{
        EditMode, EditPhase, PointerButton, PointerId, UiAction, UiTree,
        input::PointerPhase,
        layout::{LayoutPass, ViewportMetrics},
    };
    use fret_data::{DataStore, UiValue, parse_blueprint};

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut base = BaseRuntime::default();
    let amount = store.path("host.amount");
    assert!(store.set(amount, UiValue::F64(24.0)));
    let mut mount = base
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(EDIT_SOURCE).unwrap(),
            "Main",
            Default::default(),
        )
        .unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([640.0, 480.0])));
    base.sync_layout(&mut tree);

    let samples = [
        (
            FRET_POINTER_DOWN,
            PointerPhase::Down(PointerButton::Primary),
            10.0,
            0.0,
        ),
        (
            FRET_POINTER_MOVE,
            PointerPhase::Move([20.0, 0.0]),
            30.0,
            20.0,
        ),
        (
            FRET_POINTER_UP,
            PointerPhase::Up(PointerButton::Primary),
            30.0,
            0.0,
        ),
    ];
    let mut native = Vec::new();
    for (_, phase, x, _) in samples {
        base.dispatch(
            &mut tree,
            &mut store,
            mount.root(),
            phase.at(PointerId::Mouse, [x, 37.0]),
            Default::default(),
        );
        let published = store.publish_frame(&mut tree, [&mut mount]).unwrap();
        native.extend(
            published
                .actions
                .into_iter()
                .filter_map(|item| match item.action {
                    UiAction::SetPath {
                        mode: EditMode::RelativeDelta(delta),
                        phase,
                        ..
                    } => Some((
                        match phase {
                            EditPhase::Begin => FRET_PHASE_BEGIN,
                            EditPhase::Live => FRET_PHASE_LIVE,
                            EditPhase::Commit => FRET_PHASE_COMMIT,
                            EditPhase::Cancel => FRET_PHASE_CANCEL,
                        },
                        delta.to_bits(),
                    )),
                    _ => None,
                }),
        );
    }
    assert_eq!(
        native.iter().map(|(phase, _)| *phase).collect::<Vec<_>>(),
        [FRET_PHASE_BEGIN, FRET_PHASE_LIVE, FRET_PHASE_COMMIT,]
    );

    let mut host = Host::new(FretSessionDesc::default());
    let asset = Asset::compile_source(EDIT_SOURCE, &["host.amount"], &[]);
    assert_eq!(host.load(&asset), FRET_OK);
    let path = host.intern("host.amount");
    let mut tape = Vec::new();
    record(&mut tape, FRET_PATCH_F64, path, &24.0f64.to_le_bytes());
    assert_eq!(host.patch(&tape), FRET_OK);
    host.frame();
    for (wire, _, x, dx) in samples {
        assert_eq!(host.pointer(wire, x, 37.0, dx), FRET_OK);
    }
    let (actions, _) = host.actions();
    let edits: Vec<_> = actions
        .iter()
        .filter(|item| item.kind == FRET_ACTION_EDIT)
        .collect();
    assert!(edits.iter().all(|item| item.mode == FRET_EDIT_RELATIVE));
    assert_eq!(
        edits
            .iter()
            .map(|item| (item.phase, item.edit.bits))
            .collect::<Vec<_>>(),
        native
    );
    let tx = edits.last().unwrap().tx;
    let reject = |host: &mut Host| unsafe {
        fret_session_settle_edit(
            &mut *host.pool,
            host.context,
            host.session,
            tx,
            0,
            text("Host kept the original value"),
        )
    };
    assert_eq!(reject(&mut host), FRET_OK);
    let (actions, tape) = host.actions();
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].kind, FRET_ACTION_SETTLEMENT);
    assert_eq!(actions[0].tx, tx);
    assert_eq!(actions[0].status, FRET_ERR_REJECTED);
    assert_eq!(
        bytes(&tape, actions[0].name),
        b"Host kept the original value"
    );
    assert_eq!(reject(&mut host), FRET_ERR_STALE_HANDLE);
}

#[test]
fn trc_cancellation_retires_relative_leases_and_tts_drains_in_order() {
    let mut host = Host::new(FretSessionDesc::default());
    let asset = Asset::compile_source(EDIT_SOURCE, &["host.amount"], &[]);
    assert_eq!(host.load(&asset), FRET_OK);
    let amount = host.intern("host.amount");
    let mut tape = Vec::new();
    record(
        &mut tape,
        FRET_PATCH_F64,
        amount,
        &24.0f64.to_bits().to_le_bytes(),
    );
    assert_eq!(host.patch(&tape), FRET_OK);
    host.frame();
    let target = host.find("target");
    unsafe {
        assert_eq!(
            fret_session_focus(&mut *host.pool, host.context, host.session, target),
            FRET_OK
        );
        assert_eq!(
            fret_session_announce(
                &mut *host.pool,
                host.context,
                host.session,
                text("Status ready"),
                FRET_A11Y_POLITE
            ),
            FRET_OK
        );
        assert_eq!(
            fret_session_announce(
                &mut *host.pool,
                host.context,
                host.session,
                text("Controller disconnected"),
                FRET_A11Y_ASSERTIVE
            ),
            FRET_OK
        );
    }
    assert_eq!(
        host.alerts(),
        [
            (FRET_A11Y_FOCUS, "Telemetry target".into()),
            (FRET_A11Y_POLITE, "Status ready".into()),
            (FRET_A11Y_ASSERTIVE, "Controller disconnected".into()),
        ]
    );
    assert!(host.alerts().is_empty());
    assert_eq!(host.pointer(FRET_POINTER_DOWN, 10.0, 37.0, 0.0), FRET_OK);
    assert_eq!(host.pointer(FRET_POINTER_MOVE, 30.0, 37.0, 20.0), FRET_OK);
    let (started, tape) = host.actions();
    let begin = started
        .iter()
        .find(|item| item.kind == FRET_ACTION_EDIT && item.phase == FRET_PHASE_BEGIN)
        .expect("relative scrub begins a host edit");
    let live = started
        .iter()
        .find(|item| item.kind == FRET_ACTION_EDIT && item.phase == FRET_PHASE_LIVE)
        .expect("relative scrub publishes live delta");
    assert_eq!(bytes(&tape, begin.name), b"host.amount");
    assert_eq!(begin.mode, FRET_EDIT_RELATIVE);
    assert_eq!(live.mode, FRET_EDIT_RELATIVE);
    assert_eq!(f64::from_bits(live.edit.bits), 20.0);
    let cancel = |host: &mut Host| unsafe {
        fret_session_cancel_all(
            &mut *host.pool,
            host.context,
            host.session,
            FRET_CANCEL_CONTROLLER_DISCONNECTED,
        )
    };
    assert_eq!(cancel(&mut host), FRET_OK);
    let (cancelled, _) = host.actions();
    let terminal: Vec<_> = cancelled
        .iter()
        .filter(|item| item.kind == FRET_ACTION_EDIT)
        .collect();
    assert_eq!(terminal.len(), 1);
    assert_eq!(terminal[0].tx, begin.tx);
    assert_eq!(terminal[0].phase, FRET_PHASE_CANCEL);
    assert_eq!(
        terminal[0].cancel_reason,
        FRET_CANCEL_CONTROLLER_DISCONNECTED
    );
    assert_eq!(cancel(&mut host), FRET_OK);
    assert!(host.actions().0.is_empty());
    assert_eq!(
        host.pointer(FRET_POINTER_UP, 30.0, 37.0, 0.0),
        FRET_ERR_BUSY
    );
    unsafe {
        assert_eq!(
            fret_session_resume(&mut *host.pool, host.context, host.session),
            FRET_OK
        );
    }
    assert_eq!(host.pointer(FRET_POINTER_UP, 30.0, 37.0, 0.0), FRET_OK);
    assert!(
        !host
            .actions()
            .0
            .iter()
            .any(|item| item.phase == FRET_PHASE_COMMIT)
    );
}
