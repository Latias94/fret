use std::{fs, path::Path, process::Command};

use serde_json::Value;

fn report(dir: &Path, args: &[&str], success: bool) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_fret"))
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(i32::from(!success)),
        "{args:?}\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

const QUADS: &str = r#"@fret(1)
export component Main() {
    col {
        frame(w: 40px, h: 20px, bg: #446688) {}
        frame(w: 40px, h: 20px, bg: #446688, radius: 4px) {}
        text("Preview", color: #fff)
    }
}
"#;

#[test]
fn preview_and_skin_share_the_resting_quad_advisory() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("quads.fret"), QUADS).unwrap();
    let preview = report(
        dir.path(),
        &["preview", "quads.fret", "--check", "--format=json"],
        true,
    );
    let skin = report(dir.path(), &["skin", "check", "quads.fret", "--json"], true);
    let suite = report(
        dir.path(),
        &["skin", "check", "quads.fret", "--suite=l1-l2", "--json"],
        true,
    );
    for fixture in [&preview, &skin, &suite["l2"]["entries"]["Main"]] {
        let metrics = fixture["metrics"].as_object().unwrap();
        assert_eq!(metrics["fs_simple_ratio"], 0.5);
        assert!(metrics["warmed_frame_allocs"].is_null());
        assert_eq!(metrics["warmed_frame_allocs_status"], "unsupported");
        assert!(metrics["warmed_upload_bytes"].is_null());
        assert!(
            fixture["oracle"]["findings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|finding| {
                    finding["rule_id"] == "fs_simple_ratio" && finding["verdict"] == "needs_review"
                })
        );
    }
}

#[test]
fn glyph_oracle_attributes_descender_ink_only_to_an_own_clip() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("descenders.fret"),
        r#"@fret(1)
export component Main() {
    col {
        text("png", key: "self_clip", w: 100px, h: 32px, font_size: 32px, line_height: 1x, overflow: .clip, color: #fff)
        text("png", key: "enough_room", w: 100px, h: 48px, font_size: 32px, line_height: 1x, overflow: .clip, color: #fff)
        frame(w: 100px, h: 32px, overflow: .clip) {
            text("png", key: "ancestor_clip", w: 100px, h: 32px, font_size: 32px, line_height: 1x, color: #fff)
        }
        text_input(
            key: "editor_self_clip", value: "png", a11y_label: "Clipped editor",
            w: 100px, h: 32px, font_size: 32px, line_height: 1x, overflow: .clip, color: #fff,
        )
        text_input(
            key: "auto_height_editor", value: "png", a11y_label: "Auto height editor",
            w: 100px, font_size: 32px, color: #fff,
        )
    }
}
"#,
    )
    .unwrap();
    let preview = report(
        dir.path(),
        &[
            "preview",
            "descenders.fret",
            "--check",
            "--format=json",
            "--scale=1.5",
            "--overlay=descenders.png",
        ],
        false,
    );
    assert_eq!(preview["metrics"]["glyph_descender_self_clip"], "fail");
    let findings: Vec<_> = preview["oracle"]["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|finding| {
            finding["rule_id"] == "glyph_descender_self_clip" && finding["verdict"] == "fail"
        })
        .collect();
    assert_eq!(findings.len(), 2, "{preview}");
    for key in ["self_clip", "editor_self_clip"] {
        let finding = findings
            .iter()
            .find(|finding| finding["node_key"] == key)
            .unwrap();
        assert!(finding["overflow_px"][3].as_f64().unwrap() > 0.0);
        assert!(preview["overlay"].as_array().unwrap().iter().any(|mark| {
            mark["rule_id"] == "glyph_descender_self_clip" && mark["node_key"] == key
        }));
    }
}

#[test]
fn zero_ink_oracle_distinguishes_paint_visibility_from_semantic_visibility() {
    let dir = tempfile::tempdir().unwrap();
    let surface = r#"@fret(1)
export component Main() {
    frame(w: 120px, h: 48px, bg: #446688, a11y: .decorative) {
        text("Decorative", color: #fff)
    }
}
"#;
    fs::write(dir.path().join("decorative.fret"), surface).unwrap();
    let painted = report(
        dir.path(),
        &["preview", "decorative.fret", "--check", "--format=json"],
        true,
    );
    assert!(
        !painted["oracle"]["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|finding| finding["rule_id"] == "FRT-RT-013"),
        "{painted}"
    );

    assert!(painted["cpu"]["commands_drawn"].as_u64().unwrap() > 0);

    fs::write(
        dir.path().join("hidden.fret"),
        surface.replace("a11y: .decorative", "opacity: 0"),
    )
    .unwrap();
    let hidden = report(
        dir.path(),
        &["preview", "hidden.fret", "--check", "--format=json"],
        false,
    );
    assert!(
        hidden["oracle"]["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|finding| finding["rule_id"] == "FRT-RT-013" && finding["verdict"] == "fail"),
        "{hidden}"
    );

    fs::write(
        dir.path().join("absent.fret"),
        surface.replace("a11y: .decorative", "visible: false"),
    )
    .unwrap();
    let absent = report(
        dir.path(),
        &["preview", "absent.fret", "--check", "--format=json"],
        true,
    );
    assert_eq!(absent["cpu"]["commands_drawn"], 0);
    assert!(
        !absent["oracle"]["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|finding| finding["rule_id"] == "FRT-RT-013"),
        "{absent}"
    );
}

#[test]
fn trace_reports_real_frame_deltas_and_cpu_commands() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("quads.fret"), QUADS).unwrap();
    let args = ["preview", "quads.fret", "--trace", "--format=json"];
    let first = report(dir.path(), &args, true);
    let second = report(dir.path(), &args, true);
    let work = first["metrics"]["work_counts"].as_array().unwrap();
    assert_eq!(
        first["metrics"]["work_counts"],
        second["metrics"]["work_counts"]
    );
    assert!(work[0]["counts"]["layout_passes"].as_u64().unwrap() > 0);
    assert!(work[0]["counts"]["text_shapes"].as_u64().unwrap() > 0);
    let idle = work
        .iter()
        .rev()
        .find(|step| step["stage"] == "resting")
        .unwrap();
    for count in [
        "layout_passes",
        "text_shapes",
        "paint_extractions",
        "draw_cmds",
    ] {
        assert_eq!(idle["counts"][count], 0, "{idle}");
    }
    let raster = work
        .iter()
        .find(|step| step["stage"] == "rasterize")
        .unwrap();
    assert_eq!(
        raster["counts"]["cpu_draw_commands"],
        first["cpu"]["commands_drawn"]
    );
    assert!(raster["counts"]["draw_calls"].is_null());
}

#[test]
fn stress_fixtures_report_work_in_json_and_human_trace() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("stress.fret"),
        QUADS.replace("color: #fff", "color: #fff, font_size: 1rem"),
    )
    .unwrap();
    let stress = report(
        dir.path(),
        &["stress", "stress.fret", "--format=json"],
        true,
    );
    let fixtures = stress["fixtures"].as_array().unwrap();
    assert_eq!(fixtures.len(), 6);
    for fixture in fixtures {
        let work = fixture["preview"]["metrics"]["work_counts"]
            .as_array()
            .unwrap();
        assert_eq!(work[0]["stage"], "resting");
        assert!(work[0]["counts"]["layout_passes"].as_u64().unwrap() > 0);
    }
    let output = Command::new(env!("CARGO_BIN_EXE_fret"))
        .current_dir(dir.path())
        .args(["stress", "stress.fret", "--trace"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output);
    let text = String::from_utf8(output.stdout).unwrap();
    assert_eq!(text.matches("warmed_frame_allocs=unsupported").count(), 6);
    assert_eq!(
        text.lines()
            .filter(|line| line.starts_with("work "))
            .count(),
        fixtures
            .iter()
            .map(|fixture| fixture["preview"]["metrics"]["work_counts"]
                .as_array()
                .unwrap()
                .len())
            .sum::<usize>()
    );
}

#[test]
fn trace_withholds_private_text_work() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("secret.fret"),
        r#"@fret(1)
export component Main() {
    state draft: Secret<String> = "a private draft with descenders"
    text_input(w: 140px, h: 32px, a11y_label: "Password", secret: true, value <=> draft)
}
"#,
    )
    .unwrap();
    let trace = report(
        dir.path(),
        &["preview", "secret.fret", "--trace", "--format=json"],
        true,
    );
    let first = &trace["metrics"]["work_counts"][0]["counts"];
    assert!(first["layout_passes"].as_u64().unwrap() > 0);
    assert!(first["text_shapes"].is_null());
    assert!(first["draw_cmds"].is_null());
    assert!(trace["metrics"]["glyph_descender_self_clip"].is_null());
    assert!(!trace.to_string().contains("a private draft"));
}

#[cfg(feature = "gpu")]
#[test]
fn gpu_reports_uploads_from_both_submitted_frames() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("quads.fret"), QUADS).unwrap();
    report(
        dir.path(),
        &[
            "preview",
            "quads.fret",
            "--format=json",
            "--backend=gpu",
            "--size=160x120",
            "--output=cold.png",
        ],
        true,
    );
    let preview = report(
        dir.path(),
        &[
            "preview",
            "quads.fret",
            "--check",
            "--format=json",
            "--backend=gpu",
            "--size=160x120",
            "--output=warmed.png",
        ],
        true,
    );
    let metrics = &preview["metrics"];
    let work = metrics["work_counts"].as_array().unwrap();
    let counts = |stage| &work.iter().find(|step| step["stage"] == stage).unwrap()["counts"];
    assert!(metrics["gpu_adapter"]["name"].as_str().is_some());
    assert!(counts("rasterize")["uploaded_bytes"].as_u64().unwrap() > 0);
    assert_eq!(counts("warmed_rasterize")["uploaded_bytes"], 0);
    assert!(counts("warmed_rasterize")["draw_calls"].as_u64().unwrap() > 0);
    assert_eq!(metrics["warmed_upload_bytes"], 0);
    assert!(metrics["warmed_frame_allocs"].is_null());
    assert_eq!(metrics["warmed_frame_allocs_status"], "unsupported");
    assert_eq!(
        fs::read(dir.path().join("cold.png")).unwrap(),
        fs::read(dir.path().join("warmed.png")).unwrap()
    );
    let skin = report(
        dir.path(),
        &[
            "skin",
            "check",
            "quads.fret",
            "--json",
            "--backend=gpu",
            "--size=160x120",
        ],
        true,
    );
    assert_eq!(skin["metrics"]["warmed_upload_bytes"], 0);
}
