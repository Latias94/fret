use fret_core::{EditPhase, KeyCode, KeyStroke, TransactionId, input::ShortcutPlatform};
use fret_devtools::workbench::literals::{
    DurationUnit, LiteralOverrideTable, LiteralValue, ScrubEffect, ScrubError, SectionSync,
};
use fret_tooling::{Source, workbench::literal_site};

const SOURCE: &str = r#"@fret(1)
enum Phase { Idle, Open }
state phase: Phase = .Idle
const clock: Duration = 1_070ms
tokens Colors {
    brand: Color = oklch(0.4, 0.2, 0.25turn)
}
theme dim for Colors {
    brand = oklch(0.3, 0.2, 90deg)
}
export component Main() {
    choreography reveal (phase) {
        from .Idle -> .Open {
            handoff: .overlap(120ms) // keep this note
        }
        from .Open -> .Idle {
            handoff: .overlap(clock + 20ms)
        }
    }
    col(bg: $Colors.brand, opacity: 1.0 / 2.0) {
        @material(material, params: { offset: -0.25 })
    }
}
"#;

#[test]
fn only_whole_standalone_literals_offer_an_override() {
    let locate = |text: &str| literal_site(SOURCE, SOURCE.find(text).unwrap());
    for derived in ["clock +", "20ms)", "2.0"] {
        let byte = SOURCE.find(derived).unwrap();
        let byte = if derived == "20ms)" {
            SOURCE.rfind(derived).unwrap()
        } else {
            byte
        };
        assert!(literal_site(SOURCE, byte).is_none(), "{derived}");
    }
    assert_eq!(
        locate("-0.25").unwrap().value(),
        LiteralValue::Scalar(-0.25)
    );
    assert_eq!(
        locate("1_070ms").unwrap().value(),
        LiteralValue::Duration {
            amount: 1070.0,
            unit: DurationUnit::Milliseconds,
        }
    );
    let color = locate("0.25turn").unwrap();
    assert_eq!(
        &SOURCE[color.range().start..color.range().end],
        "oklch(0.4, 0.2, 0.25turn)"
    );
    assert_eq!(
        color.value(),
        LiteralValue::Oklch {
            lightness: 0.4,
            chroma: 0.2,
            hue_degrees: 90.0,
            alpha: None,
        }
    );
    assert!(locate("90deg").is_some());
    assert!(literal_site(SOURCE, SOURCE.find("1.0 /").unwrap()).is_none());
}

#[test]
fn reopened_reflection_section_reads_the_latest_revision() {
    let mut sync = SectionSync::default();
    assert!(!sync.needs_sync(1));
    sync.set_expanded(true);
    assert!(sync.needs_sync(1));
    sync.mark_synced(1);
    assert!(!sync.needs_sync(1));
    sync.set_expanded(false);
    assert!(!sync.needs_sync(2));
    sync.mark_synced(2);
    sync.set_expanded(true);
    assert!(sync.needs_sync(2));
}

#[test]
fn live_frames_preserve_source_and_commit_one_byte_range() {
    let document = Source::new("main.fret", SOURCE);
    let site = literal_site(document.text(), SOURCE.find("120ms").unwrap() + 1).unwrap();
    let tx = TransactionId(7);
    let mut table = LiteralOverrideTable::new(document.text());
    let mut effects = Vec::new();
    table
        .begin(tx, site, [14.0, 20.0], |event| effects.push(event))
        .unwrap();
    for amount in [125.0, 140.0, 166.0] {
        let value = LiteralValue::Duration {
            amount,
            unit: DurationUnit::Milliseconds,
        };
        table.live(tx, value, |_| {}).unwrap();
        assert_eq!(table.get(site.range()), Some(value));
        assert_eq!(document.text(), SOURCE);
    }
    let edit = table
        .commit(tx, document.text(), |event| effects.push(event))
        .unwrap()
        .unwrap();
    assert_eq!(edit.range, site.range());
    assert!(table.get(site.range()).is_none());
    assert_eq!(
        document
            .apply(document.version(), &[edit.into()])
            .unwrap()
            .text(),
        SOURCE.replace("120ms", "166ms")
    );
    assert!(matches!(
        effects.as_slice(),
        [
            ScrubEffect::Lease {
                phase: EditPhase::Begin,
                ..
            },
            ScrubEffect::LockCursor,
            ScrubEffect::Lease {
                phase: EditPhase::Commit,
                ..
            },
            ScrubEffect::RestoreCursor([14.0, 20.0]),
        ]
    ));
}

#[test]
fn undo_and_escape_preempt_a_live_lease_and_restore_the_cursor() {
    let site = literal_site(SOURCE, SOURCE.find("120ms").unwrap()).unwrap();
    let mut table = LiteralOverrideTable::new(SOURCE);
    let expected = LiteralValue::Duration {
        amount: 150.0,
        unit: DurationUnit::Milliseconds,
    };
    let undo = KeyStroke {
        key: KeyCode::Character("z".into()),
        modifiers: ShortcutPlatform::Control.primary_modifiers(),
        physical_key: None,
    };
    let escape = KeyStroke {
        key: KeyCode::Escape,
        modifiers: Default::default(),
        physical_key: None,
    };
    let mac_undo = KeyStroke {
        modifiers: ShortcutPlatform::MacOs.primary_modifiers(),
        ..undo.clone()
    };
    for (index, (stroke, platform, expect_undo)) in [
        (undo.clone(), ShortcutPlatform::Control, true),
        (undo, ShortcutPlatform::MacOs, true),
        (mac_undo, ShortcutPlatform::MacOs, true),
        (escape, ShortcutPlatform::Control, false),
    ]
    .into_iter()
    .enumerate()
    {
        let tx = TransactionId(index as u64 + 1);
        table.begin(tx, site, [3.0, 8.0], |_| {}).unwrap();
        table.live(tx, expected, |_| {}).unwrap();
        let mut output = Vec::new();
        assert!(table.preempt_shortcut(&stroke, platform, |event| output.push(event)));
        assert!(matches!(
            output[0],
            ScrubEffect::Lease {
                tx: actual,
                phase: EditPhase::Cancel,
                value,
                ..
            } if actual == tx && value == site.value()
        ));
        assert_eq!(output[1], ScrubEffect::RestoreCursor([3.0, 8.0]));
        if expect_undo {
            assert_eq!(&output[2..], [ScrubEffect::Undo]);
        } else {
            assert_eq!(output.len(), 2);
        }
        assert!(table.get(site.range()).is_none());
        assert_eq!(
            table.commit(tx, SOURCE, |_| {}),
            Err(ScrubError::LeaseMismatch)
        );
    }
}

#[test]
fn stale_commit_cancels_and_same_value_commit_produces_no_edit() {
    let site = literal_site(SOURCE, SOURCE.find("120ms").unwrap()).unwrap();
    let mut table = LiteralOverrideTable::new(SOURCE);
    let tx = TransactionId(9);
    table.begin(tx, site, [3.0, 8.0], |_| {}).unwrap();
    assert_eq!(table.commit(tx, SOURCE, |_| {}), Ok(None));
    table.begin(tx, site, [3.0, 8.0], |_| {}).unwrap();
    let mut effects = Vec::new();
    assert_eq!(
        table.commit(tx, "externally edited", |event| effects.push(event)),
        Err(ScrubError::Stale)
    );
    assert!(matches!(
        effects[0],
        ScrubEffect::Lease {
            phase: EditPhase::Cancel,
            ..
        }
    ));
    assert_eq!(effects[1], ScrubEffect::RestoreCursor([3.0, 8.0]));
}
