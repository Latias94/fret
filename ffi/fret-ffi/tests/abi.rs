use std::{
    fmt::Write,
    io::Write as _,
    mem::{align_of, offset_of, size_of},
    path::Path,
    process::{Command, Stdio},
};

use fret_ffi::*;

#[test]
fn c99_and_rust_agree_on_public_structs() {
    let mut c = String::from(
        r#"#include <stdio.h>
#include "fret.h"
#ifdef _WIN32
#include <fcntl.h>
#include <io.h>
#endif
int main(void) {
#ifdef _WIN32
    if (_setmode(_fileno(stdout), _O_BINARY) == -1) {
        return 1;
    }
#endif
"#,
    );
    let mut rust = String::new();
    macro_rules! layout {
        ($ty:ident, $($field:ident),* $(,)?) => {{
            let ty = stringify!($ty);
            writeln!(c, "typedef struct {{ char pad; {ty} value; }} Align{ty};").unwrap();
            writeln!(c, "printf(\"{ty} %zu %zu\\n\", sizeof({ty}), offsetof(Align{ty}, value));").unwrap();
            writeln!(rust, "{ty} {} {}", size_of::<$ty>(), align_of::<$ty>()).unwrap();
            $(
                let field = stringify!($field);
                writeln!(c, "printf(\"{field} %zu\\n\", offsetof({ty}, {field}));").unwrap();
                writeln!(rust, "{field} {}", offset_of!($ty, $field)).unwrap();
            )*
        }};
    }
    layout!(FretBytes, data, len);
    layout!(FretContextPool,);
    layout!(FretContextHandle, id);
    layout!(FretSessionHandle, id);
    layout!(FretNodeHandle, id);
    layout!(FretSymbolId, id);
    layout!(FretChainedStruct, s_type, next_in_chain);
    layout!(FretAllocator, alloc_fn, realloc_fn, free_fn, user_data);
    layout!(FretContextDesc, next_in_chain, allocator);
    layout!(
        FretSessionDesc,
        next_in_chain,
        width,
        height,
        scale,
        action_capacity,
        action_str_capacity,
        direction,
        rows
    );
    layout!(FretSessionLimits, chain, max_asset_bytes, max_virtual_rows);
    layout!(
        FretFrameDesc,
        next_in_chain,
        monotonic_ns,
        delta_seconds,
        width,
        height,
        scale
    );
    layout!(FretNameList, names, count);
    layout!(
        FretAssetDesc,
        next_in_chain,
        bytes,
        entry_name,
        host_schema_hash,
        externs,
        actions
    );
    layout!(FretVirtualRow, key, label);
    layout!(FretVirtualRows, rows, count, reserved);
    layout!(FretVirtualSource, pull_fn, user_data, count);
    layout!(
        FretVirtualWindowDesc,
        next_in_chain,
        adapter_id,
        generation,
        revision,
        first,
        visible_count,
        overscan,
        row_height,
        key_at_fn,
        index_of_fn
    );
    layout!(FretTelemetryBuffer, translation);
    layout!(FretA11yAlert, kind, reserved, text);
    layout!(FretA11yAlerts, alerts, count);
    layout!(FretTapeRange, offset, len);
    layout!(FretValuePod, kind, bytes, reserved, bits);
    layout!(
        FretActionPod,
        kind,
        phase,
        mode,
        reason,
        cancel_reason,
        status,
        seat,
        channel,
        tx,
        source_identity,
        revision,
        name,
        payload,
        edit,
        source_kind,
        flags,
        point_bits
    );
    layout!(FretActionFrame, actions, count, action_str_tape);
    layout!(FretRange32, start, count);
    layout!(FretResourceRef, kind, id);
    layout!(
        FretAtlasOp,
        page,
        format,
        flags,
        row_pitch,
        page_extent,
        origin,
        extent,
        staging
    );
    layout!(
        FretTransientDesc,
        format,
        usage,
        origin,
        extent,
        first_pass_idx,
        last_pass_idx
    );
    layout!(
        FretPassDesc,
        kind,
        load,
        target,
        commands,
        copy_source,
        copy_source_origin,
        copy_target_origin,
        copy_extent
    );
    layout!(
        FretRenderCmd,
        kind,
        vertex_count,
        id,
        reserved,
        source,
        secondary_source,
        instances,
        payload,
        scissor
    );
    layout!(
        FretGpuInstance,
        bounds,
        color,
        uv,
        radii,
        transform_x,
        transform_y,
        params,
        refs
    );
    layout!(
        FretShaderGlobals,
        target_origin,
        inv_target_extent,
        scale,
        first_instance,
        auxiliary_base_word,
        texture_alpha_mode
    );
    layout!(
        FretRenderPacket,
        atlas_ops,
        atlas_op_count,
        transients,
        transient_count,
        passes,
        pass_count,
        instance_ssbo,
        commands,
        command_count,
        atlas_staging,
        material_payloads,
        auxiliary,
        target_extent,
        scale,
        reserved
    );
    layout!(FretShaderModule, code, vertex_entry, fragment_entry);
    c.push_str("return 0;\n}\n");

    let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "fret-abi-{}{}",
        std::process::id(),
        std::env::consts::EXE_SUFFIX,
    ));
    let include = Path::new(env!("CARGO_MANIFEST_DIR")).join("include");
    let mut cc = Command::new(std::env::var_os("CC").unwrap_or_else(|| "cc".into()))
        .args(["-std=c99", "-Wall", "-Wextra", "-Werror", "-I"])
        .arg(include)
        .args(["-x", "c", "-", "-o"])
        .arg(&target)
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("a host C99 compiler is required");
    cc.stdin.take().unwrap().write_all(c.as_bytes()).unwrap();
    let built = cc.wait_with_output().unwrap();
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let measured = Command::new(&target).output();
    std::fs::remove_file(&target).unwrap();
    let measured = measured.unwrap();
    assert!(measured.status.success());
    assert_eq!(String::from_utf8(measured.stdout).unwrap(), rust);
}

#[test]
fn abi_v1_fixed_width_records() {
    assert_eq!(FRET_ABI_VERSION, 1);
    assert_eq!(FRET_DIRECTION_LTR, fret_core::Direction::Ltr as u32);
    assert_eq!(FRET_DIRECTION_RTL, fret_core::Direction::Rtl as u32);
    assert_eq!(size_of::<FretContextHandle>(), 8);
    assert_eq!(size_of::<FretSessionHandle>(), 8);
    assert_eq!(size_of::<FretNodeHandle>(), 8);
    assert_eq!(size_of::<FretSymbolId>(), 4);
    assert_eq!(size_of::<FretTelemetryBuffer>(), 64);
    assert_eq!(size_of::<FretAtlasOp>(), 48);
    assert_eq!(size_of::<FretTransientDesc>(), 32);
    assert_eq!(size_of::<FretPassDesc>(), 56);
    assert_eq!(size_of::<FretRenderCmd>(), 64);
    assert_eq!(size_of::<FretGpuInstance>(), 128);
    assert_eq!(offset_of!(FretGpuInstance, refs), 112);
    assert_eq!(size_of::<FretShaderGlobals>(), 32);
    assert_eq!(size_of::<FretValuePod>(), 24);
    assert_eq!(size_of::<FretActionPod>(), 128);
    assert_eq!(offset_of!(FretActionPod, tx), 32);
    assert_eq!(offset_of!(FretActionPod, payload), 64);
}
