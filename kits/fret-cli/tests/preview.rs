use std::{fs, io::Cursor, path::Path, process::Command};

use fret_data::{patch::CustomTagSpec, schema::PartSpec};
use serde_json::{Value, json};

fn preview(args: &[&str], success: bool) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_fret"))
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/preview"))
        .args(["preview", "--format=json"])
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

fn phase<'a>(report: &'a Value, name: &str) -> &'a str {
    report["phases"][name].as_str().unwrap()
}

#[test]
fn standalone_catalog_admits_a_control_without_claiming_to_run_it() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("knob.fret");
    let catalog = temp.path().join("controls.fret-controls.json");
    fs::write(
        &source,
        r#"@fret(1)

export component Sample() wraps headless::Knob {
    row &knob(w: 80px, h: 32px) {
        frame(w: 24px, h: 24px, bg: #445566) as part dial {}
    }
}
"#,
    )
    .unwrap();

    let args = ["--check", source.to_str().unwrap(), "--size=100x64"];
    let rejected = preview(&args, false);
    assert_eq!(phase(&rejected, "static"), "failed", "{rejected}");
    assert!(
        rejected["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| {
                item["uri"] == "knob.fret"
                    && item["message"]
                        .as_str()
                        .is_some_and(|message| message.contains("Knob"))
            }),
        "{rejected}"
    );

    const TAG: CustomTagSpec =
        CustomTagSpec::new("knob", &[]).with_parts(&[PartSpec::required("dial")]);
    let descriptor = TAG.descriptor("preview-host", 1, "preview-host.knob");
    fs::write(&catalog, descriptor.canonical_json()).unwrap();
    let admitted = preview(
        &[args.as_slice(), &["--catalog", catalog.to_str().unwrap()]].concat(),
        true,
    );
    assert_eq!(phase(&admitted, "static"), "passed", "{admitted}");
    assert_eq!(phase(&admitted, "mount"), "passed", "{admitted}");
    assert!(
        admitted["coverage"].as_array().unwrap().iter().any(|item| {
            item["kind"] == "controller"
                && item["resource"] == "knob"
                && item["node"]["rect"]["width"] == 80.0
        }),
        "{admitted}"
    );
}

#[test]
fn official_app_form_renders_reproducibly_at_the_requested_dpi() {
    let temp = tempfile::tempdir().unwrap();
    let mock = temp.path().join("mock.json");
    fs::write(&mock, r#"{"settings":{"profile":"Ada"}}"#).unwrap();
    let png = temp.path().join("settings.png");
    let args = [
        "--check",
        "app/src/settings.fret",
        "--theme",
        "light",
        "--size",
        "240x160",
        "--scale",
        "1.5",
        "--data",
        mock.to_str().unwrap(),
        "--output",
        png.to_str().unwrap(),
    ];
    let report = preview(&args, true);
    for name in ["static", "mount", "layout", "semantics", "pixels"] {
        assert_eq!(phase(&report, name), "passed", "{report}");
    }
    let semantics = report["semantics"].as_object().unwrap();
    let input = semantics
        .values()
        .find(|node| node["role"] == "TextInput")
        .unwrap();
    assert_eq!(input["value"], "Ada");
    assert_eq!(input["labelled_by"].as_array().unwrap().len(), 1);
    assert!(input["described_by"].as_array().unwrap().is_empty());
    let label = &semantics[input["labelled_by"][0].as_str().unwrap()];
    assert_eq!(label["name"], "Profile name");
    assert!(
        semantics
            .values()
            .any(|node| node["name"] == "Save settings")
    );

    let first_png = fs::read(&png).unwrap();
    let mut reader = png::Decoder::new(Cursor::new(&first_png))
        .read_info()
        .unwrap();
    assert_eq!(reader.info().size(), (360, 240));
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    reader.next_frame(&mut pixels).unwrap();
    let (pixels, remainder) = pixels.as_chunks::<4>();
    assert!(remainder.is_empty());
    assert!(pixels.iter().any(|pixel| pixel != &pixels[0]));
    assert_eq!(preview(&args, true), report);
    assert_eq!(fs::read(png).unwrap(), first_png);
}

#[test]
fn exported_password_pixels_do_not_disclose_presence_or_length() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("password.fret");
    let mock = temp.path().join("password.json");
    let png = temp.path().join("public.png");
    fs::write(
        &source,
        r##"@fret(1)
extern draft: Secret<String> = "draft"

export component Main() {
    text_input(
        w: 240px,
        h: 44px,
        bg: #fff,
        color: #000,
        secret: true,
        placeholder: "Password",
        a11y_label: "Password",
        value <=> draft,
    )
}
"##,
    )
    .unwrap();
    let mut images = Vec::new();
    for value in ["", "a", "a substantially longer password with e\u{301}"] {
        fs::write(&mock, json!({"draft": value}).to_string()).unwrap();
        let report = preview(
            &[
                source.to_str().unwrap(),
                "--size=300x100",
                "--data",
                mock.to_str().unwrap(),
                "-o",
                png.to_str().unwrap(),
            ],
            true,
        );
        assert_eq!(phase(&report, "pixels"), "passed");
        assert!(report["cpu"]["commands_drawn"].as_u64().unwrap() > 0);
        images.push(fs::read(&png).unwrap());
    }
    assert!(images.windows(2).all(|pair| pair[0] == pair[1]));
}

#[test]
fn cpu_annotation_matches_numbered_oracle_findings_and_pixels() {
    let temp = tempfile::tempdir().unwrap();
    let png = temp.path().join("annotated.png");
    let args = [
        "annotation.fret",
        "--size=380x265",
        "--scale=1.5",
        "--check",
        "--overlay",
        png.to_str().unwrap(),
    ];
    let report = preview(&args, false);
    let legend = report["overlay"].as_array().unwrap();
    let findings = report["oracle"]["findings"].as_array().unwrap();
    for rule in ["text_contrast", "clipped_child", "truncated_text"] {
        assert!(
            legend.iter().any(|mark| mark["rule_id"] == rule),
            "{rule}: {report}"
        );
    }
    let overflow = findings
        .iter()
        .find(|finding| finding["node_key"] == "viewport_overflow")
        .unwrap();
    assert!(overflow["overflow_px"][2].as_f64().unwrap() >= 50.0);

    let image = fs::read(&png).unwrap();
    let mut reader = png::Decoder::new(Cursor::new(&image)).read_info().unwrap();
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    reader.next_frame(&mut pixels).unwrap();
    let (width, height) = reader.info().size();
    assert_eq!((width, height), (570, 398));
    let region_pixel = |rect: &Value, search: [u8; 4]| {
        let rect: [u32; 4] = serde_json::from_value(rect.clone()).unwrap();
        let [left, top, w, h] = rect;
        (top..top + h).any(|row| {
            (left..left + w).any(|col| {
                let start = (4 * (row * width + col)) as usize;
                pixels[start..start + 4] == search
            })
        })
    };
    for (index, mark) in legend.iter().enumerate() {
        assert_eq!(mark["id"], format!("#{}", index + 1));
        let finding = &findings[mark["finding"].as_u64().unwrap() as usize];
        assert_eq!(finding["rule_id"], mark["rule_id"]);
        assert_eq!(finding["verdict"], "fail");
        assert!(region_pixel(&mark["pixel_box"], [255, 0, 0, 255]));
        assert!(region_pixel(&mark["badge_box"], [255, 255, 255, 255]));
    }
    assert_eq!(preview(&args, false), report);
    assert_eq!(fs::read(png).unwrap(), image);
}

#[test]
fn cpu_annotation_latency() {
    use std::time::{Duration, Instant};

    use fret_core::text::TextLayoutCache;
    use fret_cpu::{CpuTarget, CpuUiRenderer};
    use fret_render::{DamageRegion, DrawList};
    use fret_tooling::oracle::{OracleFinding, append_overlay, overlay_marks};

    let report = preview(
        &[
            "annotation.fret",
            "--size=380x265",
            "--scale=1.5",
            "--oracle",
        ],
        true,
    );
    let size: [u32; 2] = serde_json::from_value(report["fixture"]["pixel_size"].clone()).unwrap();
    let findings: Vec<OracleFinding> =
        serde_json::from_value(report["oracle"]["findings"].clone()).unwrap();
    assert!(overlay_marks(&findings, size, 1.5).len() >= 4);
    let mut list = DrawList::new();
    let mut renderer = CpuUiRenderer::new();
    let text = TextLayoutCache::new();
    let mut pixels = vec![0; (size[0] * size[1] * 4) as usize];
    let mut render = || {
        list.clear();
        let marks = overlay_marks(&findings, size, 1.5);
        append_overlay(&mut list, &marks, 1.5);
        renderer
            .render(
                &list,
                CpuTarget {
                    pixels: &mut pixels,
                    width: size[0],
                    height: size[1],
                    stride: size[0] as usize * 4,
                    format: Default::default(),
                    scale_factor: 1.5,
                },
                DamageRegion::FULL,
                &text,
            )
            .unwrap()
    };
    assert!(render().commands_drawn > 0);
    let mut samples = [Duration::ZERO; 101];
    for sample in &mut samples {
        let start = Instant::now();
        std::hint::black_box(render());
        *sample = start.elapsed();
    }
    samples.sort_unstable();
    let median = samples[50];
    eprintln!("CPU annotation-only pass median {median:?}");
    if !cfg!(debug_assertions) {
        assert!(median < Duration::from_millis(1));
    }
}

#[test]
fn public_preview_redacts_password_paint_and_text_scale_evidence() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("editor.fret");
    let mock = temp.path().join("mock.json");
    let png = temp.path().join("editor.png");
    fs::write(
        &source,
        r#"@fret(1)
extern draft: Secret<String> = "draft"
extern readonly caption: String = "caption"

export component Main() {
    col(bg: #091625) {
        text_input(
            key: "private_editor",
            test_id: "private_test_id",
            secret: true,
            value <=> draft,
            placeholder: "Password",
            select_all_on_focus: true,
            caret_blink_ms: 16,
            w: 120px,
            h: 28px,
            color: #fff,
            bg: #246,
            border_width: 2px,
            border_color: #246,
        ) {
            when .focus_visible { border_color: #fff }
        }
        text(draft, w: 120px, h: 12px)
        text(caption, key: "caption", w: 150px, h: 50px, font_size: 0.75rem, color: #fff)
    }
}
"#,
    )
    .unwrap();
    let args = [
        "--check",
        source.to_str().unwrap(),
        "--size=160x100",
        "--text-scale=2",
        "--focus=private_editor",
        "--data",
        mock.to_str().unwrap(),
        "--out",
        png.to_str().unwrap(),
    ];
    let capture = |draft: &str, caption: &str| {
        fs::write(
            &mock,
            json!({"draft": draft, "caption": caption}).to_string(),
        )
        .unwrap();
        (preview(&args, true), fs::read(&png).unwrap())
    };
    let (baseline, pixels) = capture("", "");
    assert_eq!(phase(&baseline, "pixels"), "passed");
    let mut reader = png::Decoder::new(Cursor::new(&pixels)).read_info().unwrap();
    let mut rgba = vec![0; reader.output_buffer_size().unwrap()];
    reader.next_frame(&mut rgba).unwrap();
    let (rgba, remainder) = rgba.as_chunks::<4>();
    assert!(remainder.is_empty());
    assert!(rgba.contains(&[0x22, 0x44, 0x66, 0xff]));

    let editor = baseline["semantics"]
        .as_object()
        .unwrap()
        .values()
        .find(|node| node["role"] == "PasswordInput")
        .unwrap();
    assert_eq!(editor["focused"], true);
    for property in ["value", "test_id", "placeholder"] {
        assert!(editor[property].is_null());
    }
    assert!(!baseline.to_string().contains("private_editor"));
    let oracle_has = |report: &Value, rule: &str, verdict: &str| {
        report["oracle"]["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|finding| finding["rule_id"] == rule && finding["verdict"] == verdict)
    };
    assert!(oracle_has(&baseline, "FRT-RT-008", "pass"));
    assert!(oracle_has(&baseline, "focus_indicator", "pass"));
    assert!(oracle_has(&baseline, "text-scale-2x", "needs_review"));
    for draft in ["x", "A long private draft with e\u{301} and 🦊"] {
        let (report, image) = capture(draft, "");
        assert_eq!(report, baseline);
        assert!(
            image == pixels,
            "public pixels changed with the password draft"
        );
    }
    let (report, image) = capture("x", "Caption");
    assert!(image != pixels, "public text must still paint");
    assert!(oracle_has(&report, "text-scale-2x", "pass"));
}

#[test]
fn studio_panel_renders_all_three_palettes() {
    let temp = tempfile::tempdir().unwrap();
    let png = temp.path().join("studio.png");
    let mut images = Vec::new();
    for (theme, entry) in [
        ("light", "Light"),
        ("dark", "Dark"),
        ("high-contrast", "Dark"),
    ] {
        let report = preview(
            &[
                "--check",
                "studio/src/studio.fret",
                "--entry",
                entry,
                "--size=240x96",
                "--theme",
                theme,
                "--out",
                png.to_str().unwrap(),
            ],
            true,
        );
        assert_eq!(phase(&report, "pixels"), "passed", "{report}");
        assert!(
            report["semantics"]
                .as_object()
                .unwrap()
                .values()
                .any(|node| { node["role"] == "Status" && node["name"] == "Scene ready" })
        );
        let image = fs::read(&png).unwrap();
        assert!(!images.contains(&image), "{theme} must affect the pixels");
        images.push(image);
    }
}

#[test]
fn studio_outliner_guide_slots_can_have_zero_width() {
    let report = preview(
        &[
            "--check",
            "studio/src/studio.fret",
            "--entry=Outliner",
            "--size=720x820",
        ],
        true,
    );
    assert!(
        report["oracle"]["findings"]
            .as_array()
            .unwrap()
            .iter()
            .all(|finding| finding["rule_id"] != "zero_width")
    );
}

#[test]
fn coverage_names_host_dependencies_and_counts_skipped_cpu_draws() {
    let report = preview(
        &["--check", "coverage/src/main.fret", "--size=128x100"],
        true,
    );
    assert_eq!(phase(&report, "static"), "passed", "{report}");
    assert_eq!(phase(&report, "mount"), "passed", "{report}");
    assert_eq!(phase(&report, "layout"), "limited", "{report}");
    assert_eq!(phase(&report, "semantics"), "limited", "{report}");
    assert_eq!(phase(&report, "pixels"), "limited", "{report}");
    let coverage = report["coverage"].as_array().unwrap();
    for (kind, resource) in [
        ("render_slot", "8"),
        ("material", "glass"),
        ("texture", "assets/poster.svg"),
        ("controller", "data_table"),
        ("host_slot", "extension"),
    ] {
        assert!(
            coverage.iter().any(|limit| {
                limit["kind"] == kind
                    && limit["resource"] == resource
                    && limit["node"]["rect"].is_object()
            }),
            "{kind}: {report}"
        );
    }
    assert_eq!(report["cpu"]["unsupported_slots"], 1, "{report}");
    assert_eq!(report["cpu"]["unsupported_materials"], 0, "{report}");
    assert_eq!(report["cpu"]["unsupported_transforms"], 0, "{report}");
}

#[test]
fn reports_exact_geometry_and_accessibility_failures_with_rtl_and_pseudo_text() {
    let report = preview(
        &[
            "--check",
            "localized/src/main.fret",
            "--size",
            "100x50",
            "--rtl",
            "--pseudo-l10n",
        ],
        false,
    );
    assert_eq!(report["fixture"]["locale"], "ar-XB");
    assert_eq!(phase(&report, "static"), "passed", "{report}");
    assert_eq!(phase(&report, "layout"), "failed", "{report}");
    assert_eq!(phase(&report, "semantics"), "failed", "{report}");
    let issues = report["issues"].as_array().unwrap();
    let issue = |kind: &str| issues.iter().find(|issue| issue["kind"] == kind).unwrap();
    assert_eq!(issue("clipped_child")["node"]["key"], "overflow");
    assert_eq!(
        issue("clipped_child")["node"]["rect"],
        json!({"x":70.0,"y":0.0,"width":30.0,"height":10.0})
    );
    assert_eq!(issue("missing_accessible_name")["node"]["key"], "unnamed");
    assert_eq!(issue("missing_accessible_name")["node"]["rect"]["x"], 60.0);
    assert!(
        report["semantics"]
            .as_object()
            .unwrap()
            .values()
            .any(|node| {
                node["name"]
                    .as_str()
                    .is_some_and(|name| name.starts_with("[\u{202e}Ŕéåðý"))
            }),
        "{report}"
    );
}

#[test]
fn missing_data_limits_only_the_accessible_names_that_use_it() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("names.fret");
    let authored = r#"@fret(1)

extern host_caption: String = "host.caption"

export component Main() {
    let caption = host_caption
    col {
        button(key: "bound_label", w: 100px, h: 24px, a11y_label: host_caption)
        button(key: "bound_text", w: 100px, h: 24px) {
            text(caption, w: 100px, h: 24px)
        }
    }
}
"#;
    fs::write(&source, authored).unwrap();
    let args = ["--check", source.to_str().unwrap(), "--size=128x100"];
    let report = preview(&args, true);
    assert_eq!(phase(&report, "semantics"), "limited", "{report}");
    let coverage = report["coverage"].as_array().unwrap();
    for key in ["bound_label", "bound_text"] {
        assert!(
            coverage.iter().any(|limit| {
                limit["kind"] == "missing_accessible_name"
                    && limit["resource"] == "host.caption"
                    && limit["node"]["key"] == key
            }),
            "{report}"
        );
    }

    let independent = authored.replace(
        "        button(key: \"bound_label\"",
        "        button(key: \"static\", w: 100px, h: 24px)\n        button(key: \"bound_label\"",
    );
    fs::write(&source, independent).unwrap();
    let report = preview(&args, false);
    assert_eq!(phase(&report, "semantics"), "failed", "{report}");
    let missing: Vec<_> = report["issues"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|issue| issue["kind"] == "missing_accessible_name")
        .map(|issue| issue["node"]["key"].as_str().unwrap())
        .collect();
    assert_eq!(missing, ["static"], "{report}");

    fs::write(&source, authored).unwrap();
    let mock = temp.path().join("mock.json");
    fs::write(&mock, r#"{"host":{"caption":""}}"#).unwrap();
    let report = preview(
        &[args.as_slice(), &["--data", mock.to_str().unwrap()]].concat(),
        false,
    );
    assert_eq!(phase(&report, "semantics"), "failed", "{report}");
    assert_eq!(
        report["issues"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|issue| issue["kind"] == "missing_accessible_name")
            .count(),
        2,
        "{report}"
    );
}

#[test]
fn static_errors_block_mount_and_leave_pixel_coverage_unverified() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("bad.fret");
    fs::write(
        &source,
        "@fret(1)\nexport component Main() { frame(w: 16bogus) {} }\n",
    )
    .unwrap();
    let png = temp.path().join("bad.png");
    let report = preview(
        &[
            "--check",
            source.to_str().unwrap(),
            "-o",
            png.to_str().unwrap(),
        ],
        false,
    );
    assert_eq!(phase(&report, "static"), "failed");
    for name in ["mount", "layout", "semantics", "pixels"] {
        assert_eq!(phase(&report, name), "limited");
    }
    assert!(!report["diagnostics"].as_array().unwrap().is_empty());
    assert!(!png.exists());
}

#[test]
fn human_format_reports_coverage_and_cpu_skip_counts() {
    let sources = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/preview");
    let output = Command::new(env!("CARGO_BIN_EXE_fret"))
        .current_dir(sources)
        .args([
            "preview", "--check", "--format", "human", "--size", "128x100",
        ])
        .arg("coverage/src/main.fret")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let report = String::from_utf8(output.stdout).unwrap();
    assert!(report.contains("pixels limited"), "{report}");
    assert!(
        report.contains("coverage render_slot \"8\" key=\"arena\" path=\"/index/0/key/arena/0\" rect=[0, 0, 80, 12]"),
        "{report}"
    );
    assert!(report.contains("cpu unsupported_slots=1"), "{report}");
}

#[cfg(not(feature = "gpu"))]
#[test]
fn default_build_reports_that_gpu_preview_is_unavailable() {
    let report = preview(
        &[
            "--check",
            "coverage/src/main.fret",
            "--size=128x100",
            "--backend=gpu",
        ],
        false,
    );
    assert_eq!(phase(&report, "mount"), "passed", "{report}");
    assert_eq!(phase(&report, "pixels"), "failed", "{report}");
    assert!(report["issues"].as_array().unwrap().iter().any(|issue| {
        issue["message"]
            .as_str()
            .is_some_and(|message| message.contains("gpu feature"))
    }));
}

#[test]
fn unprovided_bool_extern_mounts_as_false_while_reporting_host_data_limit() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("bool_extern.fret");
    fs::write(
        &source,
        r#"@fret(1)

extern readonly show_banner: Bool = "hud.show_banner"

export component Main() {
    let label = show_banner ? "Shown" : "Hidden"
    col(w: 120px, h: 40px) {
        text(label)
        if show_banner {
            text("Banner")
        }
    }
}
"#,
    )
    .unwrap();
    let report = preview(
        &["--check", source.to_str().unwrap(), "--size=120x40"],
        true,
    );
    assert_eq!(phase(&report, "static"), "passed", "{report}");
    assert_eq!(phase(&report, "mount"), "passed", "{report}");
    assert!(
        report["semantics"]
            .as_object()
            .unwrap()
            .values()
            .any(|node| node["name"] == "Hidden"),
        "{report}"
    );
    assert!(
        report["coverage"]
            .as_array()
            .unwrap()
            .iter()
            .any(|limit| limit["kind"] == "host_data" && limit["resource"] == "hud.show_banner"),
        "{report}"
    );
}

#[cfg(feature = "gpu")]
#[test]
fn phantom_renders_offscreen_around_the_unavailable_host_render_slot() {
    let phantom = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/phantom_hud.fret");
    let temp = tempfile::tempdir().unwrap();
    let png = temp.path().join("phantom.png");
    // The fixture's title can exceed its layout box with the bundled font.
    let report = preview(
        &[
            phantom.to_str().unwrap(),
            "--entry=PhantomHud",
            "--backend",
            "gpu",
            "--size",
            "1280x720",
            "-o",
            png.to_str().unwrap(),
        ],
        true,
    );
    assert_eq!(phase(&report, "static"), "passed", "{report}");
    assert_eq!(phase(&report, "mount"), "passed", "{report}");
    assert_eq!(phase(&report, "pixels"), "limited", "{report}");
    assert!(report["coverage"].as_array().unwrap().iter().any(|limit| {
        limit["kind"] == "render_slot"
            && limit["resource"] == "8"
            && limit["node"]["key"] == "arena"
    }));
    let mut reader = png::Decoder::new(Cursor::new(fs::read(png).unwrap()))
        .read_info()
        .unwrap();
    assert_eq!(reader.info().size(), (1280, 720));
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    reader.next_frame(&mut pixels).unwrap();
    let (pixels, remainder) = pixels.as_chunks::<4>();
    assert!(remainder.is_empty());
    assert!(pixels.iter().any(|pixel| pixel[3] > 0));
}

#[test]
fn oracle_reports_square_flush_corners_and_ellipsized_alerts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("oracle.fret");
    let source = r#"@fret(1)
export component Main() {
    col {
        frame(w: 110px, h: 30px, radius: 8px, overflow: .clip) {
            frame(key: "flush", w: 110px, h: 24px, bg: #fff) {}
        }
        col(role: .alert) {
            text(
                "The provided account could not be verified",
                key: "error",
                w: 55px,
                h: 26px,
                font_size: 14px,
                truncate: true,
            )
        }
    }
}
"#;
    fs::write(&path, source).unwrap();
    let args = [
        "--check",
        path.to_str().unwrap(),
        "--size=128x100",
        "--text-scale=2",
    ];
    let report = preview(&args, false);
    assert_eq!(report["oracle"]["schema_version"], 1);
    assert_eq!(report["oracle"]["verdict"], "fail");
    assert_eq!(phase(&report, "layout"), "failed");
    let findings = report["oracle"]["findings"].as_array().unwrap();
    assert!(findings.iter().any(|f| f["rule_id"] == "FRT-RT-006"
        && f["node_key"] == "flush"
        && f["measurements"]["inner"] == 0.0
        && f["related_spans"].as_array().unwrap().len() == 2));
    assert!(
        findings
            .iter()
            .any(|f| f["rule_id"] == "truncated_text" && f["node_key"] == "error")
    );
    assert!(
        findings
            .iter()
            .any(|f| f["coverage_limit"] == "non_scalable_px_fonts")
    );

    let ordinary = source
        .replace("(role: .alert)", "")
        .replace("font_size: 14px", "font_size: 0.875rem")
        .replace("The provided account could not be verified", "OK")
        .replace("h: 26px", "h: 38px")
        .replace("bg: #fff", "bg: #fff, radius: 8px");
    fs::write(&path, ordinary).unwrap();
    let report = preview(&args, true);
    let findings = report["oracle"]["findings"].as_array().unwrap();
    assert!(!findings.iter().any(|f| f["rule_id"] == "FRT-RT-006"
        || f["rule_id"] == "truncated_text"
        || f["coverage_limit"] == "non_scalable_px_fonts"));
    let scale = findings
        .iter()
        .find(|finding| finding["rule_id"] == "text-scale-2x")
        .unwrap();
    assert_eq!(scale["verdict"], "pass");
    assert_eq!(
        scale["measurements"]["physical_ppem"],
        json!([[14.0, 28.0]])
    );
    assert_eq!(scale["repro"]["text_scale"], 2.0);
    assert_eq!(scale["repro"]["warmup_frames"], 3);
    assert!(scale["repro"]["sampled_frames"].as_u64().unwrap() >= 2);
}

#[test]
fn double_text_scale_rejects_flat_fonts_and_new_overlapping_text() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("scaling.fret");
    let source = r#"@fret(1)
export component Main() {
    row {
        text("AA", w: 26px, h: 40px, font_size: 0.75rem)
        text("BB", w: 80px, h: 40px, font_size: 0.75rem)
    }
}
"#;
    fs::write(&path, source).unwrap();
    let args = ["--check", path.to_str().unwrap(), "--size=128x100"];
    preview(&args, true);
    let args = [args[0], args[1], args[2], "--text-scale=2"];
    let failed = preview(&args, false);
    let findings = failed["oracle"]["findings"].as_array().unwrap();
    assert!(
        findings
            .iter()
            .any(|finding| finding["rule_id"] == "truncated_text")
    );
    let overlapping = source
        .replace("w: 26px", "w: 50px")
        .replace("w: 80px", "w: 80px, margin_start: -22px");
    fs::write(&path, overlapping).unwrap();
    preview(&args[..3], true);
    let failed = preview(&args, false);
    assert!(
        failed["oracle"]["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|finding| finding["rule_id"] == "text-scale-2x"
                && finding["measurements"]["new_overlap"].is_object()),
        "{failed}"
    );

    fs::write(&path, source.replace("0.75rem", "12px")).unwrap();
    let fixed = preview(&args, false);
    assert!(
        fixed["oracle"]["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|finding| {
                finding["rule_id"] == "text-scale-2x"
                    && finding["verdict"] == "fail"
                    && finding["coverage_limit"] == "non_scalable_px_fonts"
            })
    );
}

#[test]
fn active_audit_waivers_keep_evidence_but_expired_waivers_do_not_change_exit_status() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("audit.fret");
    fs::write(
        &path,
        "@fret(1)\nexport component Main() { button(w: 60px, h: 24px) }\n",
    )
    .unwrap();
    let args = ["--check", path.to_str().unwrap(), "--size=128x100"];
    let initial = preview(&args, false);
    assert_eq!(initial["oracle"]["verdict"], "fail");
    let baseline = r#"
[[waiver]]
rule = "missing_accessible_name"
file = "audit.fret"
owner = "design-system"
rationale = "Verify the optional migration path"
expires = 9999-12-31
"#;
    let baseline_file = dir.path().join("fret-audit-baseline.toml");
    fs::write(&baseline_file, baseline).unwrap();
    let report = preview(&args, true);
    assert_eq!(report["issues"][0]["waived"], true);
    assert_eq!(phase(&report, "semantics"), "passed");
    let finding = |report: &Value| {
        report["oracle"]["findings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|finding| finding["rule_id"] == "missing_accessible_name")
            .unwrap()
            .clone()
    };
    assert_eq!(finding(&report)["verdict"], "fail");
    assert_eq!(finding(&report)["baseline"]["owner"], "design-system");
    fs::write(baseline_file, baseline.replace("9999-12-31", "2000-01-01")).unwrap();
    assert_eq!(finding(&preview(&args, false))["baseline"]["expired"], true);
}

#[test]
fn check_distinguishes_bounded_animation_from_a_continuous_wake() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wake.fret");
    let source = r#"@fret(1)
keyframes pulse {
    from { opacity: 0.4 }
    to { opacity: 1.0 }
}
export component Main() {
    frame(w: 40px, h: 24px, bg: #212121)
        @animation(track: "pulse", frames: pulse, duration: 400ms, curve: .linear, iterations: 1) {}
}
"#;
    let args = ["--check", path.to_str().unwrap(), "--size=128x100"];
    fs::write(&path, source).unwrap();
    let bounded = preview(&args, true);
    let wake = &bounded["oracle"]["findings"][0];
    assert_eq!(wake["rule_id"], "FRT-RT-008");
    assert_eq!(wake["verdict"], "pass");
    assert_eq!(wake["measurements"]["active"]["motion_busy"], true);
    assert_eq!(wake["measurements"]["idle"]["motion_busy"], false);
    fs::write(
        &path,
        source.replace("iterations: 1", "iterations: .infinite"),
    )
    .unwrap();
    let persistent = preview(&args, false);
    let wake = &persistent["oracle"]["findings"][0];
    assert_eq!(wake["verdict"], "fail");
    assert_eq!(wake["repro"]["sampled_frames"], 117);
}

#[test]
fn an_unreachable_focus_target_exits_with_constraint_failure() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("focus.fret");
    fs::write(
        &path,
        "@fret(1)\nexport component Main() { frame(w: 40px, h: 40px, bg: #123) {} }\n",
    )
    .unwrap();
    let report = preview(
        &[
            "--check",
            path.to_str().unwrap(),
            "--size=128x100",
            "--focus=missing",
        ],
        false,
    );
    assert_eq!(report["oracle"]["cannot_satisfy_constraints"], true);
    assert_eq!(report["oracle"]["verdict"], "fail");
    assert_eq!(phase(&report, "layout"), "passed");
}

#[test]
fn preview_check_reports_drawlist_focus_mixed_scrub_long_overlay_and_preference_replay() {
    let dir = tempfile::tempdir().unwrap();

    // 1. FRT-RT-009 (drawlist-focus-indicator): missing focus indicator fails, visible ring passes.
    let focus_path = dir.path().join("focus_ring.fret");
    let no_ring = r#"@fret(1)
export component Main() {
    col(w: 160px, h: 80px, bg: #121212) {
        button(key: "target", w: 80px, h: 28px, bg: #262626, border_width: 2px, border_color: #262626) {
            text("Save", color: #fff)
        }
    }
}
"#;
    fs::write(&focus_path, no_ring).unwrap();
    let failed_focus = preview(
        &[
            "--check",
            focus_path.to_str().unwrap(),
            "--size=160x80",
            "--focus=target",
        ],
        false,
    );
    assert!(
        failed_focus["oracle"]["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["rule_id"] == "drawlist-focus-indicator" && f["verdict"] == "fail"),
        "{failed_focus}"
    );
    let with_ring = no_ring.replace(
        "            text(\"Save\"",
        "            when .focus_visible { border_color: #fff }\n            text(\"Save\"",
    );
    fs::write(&focus_path, with_ring).unwrap();
    let passed_focus = preview(
        &[
            "--check",
            focus_path.to_str().unwrap(),
            "--size=160x80",
            "--focus=target",
        ],
        true,
    );
    assert!(
        passed_focus["oracle"]["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["rule_id"] == "drawlist-focus-indicator" && f["verdict"] == "pass"),
        "{passed_focus}"
    );

    // 2. FRT-RT-010 (mixed-channel-scrub): distinct scrub-group channels pass relative scrub;
    // collapsing channels onto a shared absolute target fails.
    let scrub_path = dir.path().join("scrub.fret");
    let relative_scrub = r#"@fret(1)
component Scrub(inout! value: Number, label: String) wraps headless::DragNumber {
    row(value <=> value, scrub_group: "pos") {
        frame(w: 96px, h: 28px, bg: #262626) as part handle {}
        text_input(w: 48px, h: 28px, a11y_label: label) as part input
    }
}

export component Main() {
    state x: Number = 10.0
    state y: Number = 25.0
    col(w: 200px, h: 120px, align_x: .start) {
        Scrub(value <=> x, label: "X")
        Scrub(value <=> y, label: "Y")
    }
}
"#;
    fs::write(&scrub_path, relative_scrub).unwrap();
    let scrub_pass = preview(
        &["--check", scrub_path.to_str().unwrap(), "--size=200x120"],
        true,
    );
    assert!(
        scrub_pass["oracle"]["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["rule_id"] == "mixed-channel-scrub" && f["verdict"] == "pass"),
        "{scrub_pass}"
    );
    let collapsed_scrub = r#"@fret(1)
component Scrub(value: Number, inout! x: Number, inout! y: Number, label: String) wraps headless::DragNumber {
    row(value: value, scrub_group: "pos") {
        on change(next) => { set x = next; set y = next }
        frame(w: 96px, h: 28px, bg: #262626) as part handle {}
        text_input(w: 48px, h: 28px, a11y_label: label) as part input
    }
}

export component Main() {
    state x: Number = 10.0
    state y: Number = 25.0
    col(w: 200px, h: 120px, align_x: .start) {
        Scrub(value: x, x <=> x, y <=> y, label: "X")
        Scrub(value: y, x <=> x, y <=> y, label: "Y")
    }
}
"#;
    fs::write(&scrub_path, collapsed_scrub).unwrap();
    let scrub_fail = preview(
        &["--check", scrub_path.to_str().unwrap(), "--size=200x120"],
        false,
    );
    assert!(
        scrub_fail["oracle"]["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["rule_id"] == "mixed-channel-scrub" && f["verdict"] == "fail"),
        "{scrub_fail}"
    );

    // 3. FRT-RT-011 & FRT-RT-012: overflowing unscrollable overlay fails;
    // constrained scrollable local select passes both long-overlay-scrollability and
    // interactive-preference-replay (HighContrast + ReducedMotion + RTL).
    let overlay_path = dir.path().join("overlay.fret");
    let unscrollable = r#"@fret(1)
export component Main() wraps headless::Select {
    col &picker(open: true, a11y_label: "Choose")
        @portal_host(space: .local, clip: .surface, modal: .surface) {
        row &trigger(w: 120px, h: 24px, a11y_label: "Choose") as part trigger {
            text("Choose")
        }
        col(w: 140px, h: 240px) as part content @portal(to: &picker)
            @anchor_to(&trigger, placement: .bottom_start, collision: .flip_shift) {
            text("One", item_key: "1", w: 140px, h: 48px) as part option
            text("Two", item_key: "2", w: 140px, h: 48px) as part option
            text("Three", item_key: "3", w: 140px, h: 48px) as part option
            text("Four", item_key: "4", w: 140px, h: 48px) as part option
            text("Five", item_key: "5", w: 140px, h: 48px) as part option
        }
    }
}
"#;
    fs::write(&overlay_path, unscrollable).unwrap();
    let overlay_fail = preview(
        &["--check", overlay_path.to_str().unwrap(), "--size=200x120"],
        false,
    );
    assert!(
        overlay_fail["oracle"]["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["rule_id"] == "long-overlay-scrollability" && f["verdict"] == "fail"),
        "{overlay_fail}"
    );

    let interactive_select = r#"@fret(1)
export component Main() wraps headless::Select {
    state open: Bool = false
    state choice: String = "1"
    col &picker(open <=> open, value <=> choice, a11y_label: "Choose")
        @portal_host(space: .local, clip: .surface, modal: .surface) {
        row &trigger(w: 120px, h: 28px, a11y_label: "Choose") as part trigger {
            text("Choose")
        }
        col(w: 140px, h: 84px) as part content @portal(to: &picker)
            @anchor_to(&trigger, placement: .bottom_start, collision: .flip_shift) {
            scroll_view(w: 140px, h: 100%, axis: .y, a11y_label: "Choices") {
                col(w: 140px) {
                    text("One", item_key: "1", w: 140px, h: 28px) as part option
                    text("Two", item_key: "2", w: 140px, h: 28px) as part option
                    text("Three", item_key: "3", w: 140px, h: 28px) as part option
                    text("Four", item_key: "4", w: 140px, h: 28px) as part option
                    text("Five", item_key: "5", w: 140px, h: 28px) as part option
                }
            }
        }
    }
}
"#;
    fs::write(&overlay_path, interactive_select).unwrap();
    let overlay_pass = preview(
        &["--check", overlay_path.to_str().unwrap(), "--size=240x180"],
        true,
    );
    let findings = overlay_pass["oracle"]["findings"].as_array().unwrap();
    assert!(
        findings
            .iter()
            .any(|f| f["rule_id"] == "long-overlay-scrollability" && f["verdict"] == "pass"),
        "{overlay_pass}"
    );
    assert!(
        findings
            .iter()
            .any(|f| f["rule_id"] == "interactive-preference-replay" && f["verdict"] == "pass"),
        "{overlay_pass}"
    );

    // 4. FRT-RT-012 negative case: overlay collapses out of viewport when RTL flips live.
    let broken_rtl_overlay = interactive_select.replace("h: 84px", "h: $view.is_rtl ? 0px : 84px");
    fs::write(&overlay_path, broken_rtl_overlay).unwrap();
    let rtl_fail = preview(
        &["--check", overlay_path.to_str().unwrap(), "--size=240x180"],
        false,
    );
    assert!(
        rtl_fail["oracle"]["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["rule_id"] == "interactive-preference-replay" && f["verdict"] == "fail"),
        "{rtl_fail}"
    );
}
