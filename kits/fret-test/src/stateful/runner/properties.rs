use std::{
    cell::RefCell,
    mem,
    panic::{self, AssertUnwindSafe},
    sync::Once,
};

use super::*;
use crate::{
    ddmin,
    stateful::{
        decode_ops,
        ops::{DecodedOp, decoded_ops},
    },
};
use fret_core::{EditPhase, UiAction};

fn start_number_edit() -> (Oracle, UiAction) {
    let mut oracle = Oracle::new();
    let mut checking = |_, _| {};
    let mut frames = test_frames(&mut checking);
    frames.present(&mut oracle.ui, STEP, "initial");
    oracle.number.edit(&mut oracle.ui, 42);
    let begin = oracle
        .ui
        .take_output()
        .actions
        .into_iter()
        .find(|action| {
            matches!(
                action,
                UiAction::SetPath {
                    phase: EditPhase::Begin,
                    ..
                }
            )
        })
        .expect("published numeric Begin");
    frames.check_edits(&mut oracle.ui);
    (oracle, begin)
}

fn test_frames(checking: &mut dyn FnMut(Option<UiOp>, &'static str)) -> FrameAudit<'_> {
    FrameAudit {
        operation: None,
        checked_frames: 0,
        checking,
    }
}

#[test]
#[should_panic(expected = "multiple edit terminals")]
fn a_cancel_after_a_published_commit_fails_the_lifecycle_oracle() {
    let (mut oracle, mut begin) = start_number_edit();
    oracle.number.submit(&mut oracle.ui);
    let UiAction::SetPath { phase, .. } = &mut begin else {
        unreachable!()
    };
    *phase = EditPhase::Cancel;
    oracle.ui.tree.emit_action(begin);
    let _ = oracle.ui.take_output();
}

#[test]
#[should_panic(expected = "missing edit terminal")]
fn a_dropped_cancel_fails_the_lifecycle_oracle() {
    let (mut oracle, _) = start_number_edit();
    oracle.number.cancel(&mut oracle.ui);
    let drained: Vec<_> = oracle.ui.tree.drain_actions().collect();
    assert!(matches!(
        drained.as_slice(),
        [UiAction::SetPath {
            phase: EditPhase::Cancel,
            ..
        }]
    ));
    oracle
        .ui
        .replay_audit
        .as_ref()
        .unwrap()
        .finish(&mut oracle.observed);
}

#[test]
#[should_panic(expected = "edit lease refers to a retired occupant")]
fn an_edit_lease_left_live_after_editor_rebinding_fails() {
    let (mut oracle, _) = start_number_edit();
    let editor = node(&oracle.ui, "editor");
    let edit = oracle.number.edit_key(&oracle.ui).unwrap();
    oracle.ui.tree.retire_occupant(editor).unwrap();
    // Omit the Base retirement pass to simulate a surviving controller lease.
    assert_eq!(oracle.number.edit_key(&oracle.ui), Some(edit));
    test_frames(&mut |_, _| {}).check_edits(&mut oracle.ui);
}

#[test]
#[should_panic(expected = "missing scrub terminal before cleanup")]
fn a_dropped_scrub_cancel_fails_at_the_terminal_boundary() {
    let (mut oracle, _) = start_number_edit();
    let edit = oracle.number.edit_key(&oracle.ui).unwrap();
    oracle.number.cancel(&mut oracle.ui);
    let terminal = oracle.ui.tree.drain_actions().next().expect("scrub Cancel");
    assert!(matches!(
        terminal,
        UiAction::SetPath {
            phase: EditPhase::Cancel,
            ..
        }
    ));
    check_scrub_terminal(&mut oracle.ui, edit, PointerId::Mouse, EditPhase::Cancel);
}

#[test]
#[should_panic(expected = "outside its mount root")]
fn a_bad_intermediate_frame_fails_before_the_next_dispatch() {
    let mut oracle = Oracle::new();
    let mut checking = |_, _| {};
    let mut frames = test_frames(&mut checking);
    frames.present(&mut oracle.ui, STEP, "initial");
    let caption = node(&oracle.ui, "caption");
    oracle.ui.tree.detach_subtree(caption).unwrap();
    frames.present(&mut oracle.ui, STORM_STEP, "drag after reload");
}

#[derive(Debug, PartialEq, Eq)]
struct AssertionTag {
    oracle: &'static str,
    operation: Option<mem::Discriminant<UiOp>>,
    site: Option<(String, u32, u32)>,
}

struct Failure {
    tag: AssertionTag,
    message: String,
}

enum CaptureSite {
    Idle,
    Armed,
    Recorded(Option<(String, u32, u32)>),
}

thread_local! {
    static ASSERTION_SITE: RefCell<CaptureSite> = const { RefCell::new(CaptureSite::Idle) };
}

fn failure(replay: impl FnOnce(&mut dyn FnMut(Option<UiOp>, &'static str))) -> Option<Failure> {
    // Preserve the panic hook for threads outside a replay. The assertion location is
    // stable when shrinking changes the IDs or geometry in the panic message.
    static INSTALL_HOOK: Once = Once::new();
    INSTALL_HOOK.call_once(|| {
        let previous = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            let captured = ASSERTION_SITE.with_borrow_mut(|state| {
                if matches!(state, CaptureSite::Idle) {
                    return false;
                }
                *state = CaptureSite::Recorded(
                    info.location()
                        .map(|site| (site.file().to_owned(), site.line(), site.column())),
                );
                true
            });
            if !captured {
                previous(info);
            }
        }));
    });
    ASSERTION_SITE.replace(CaptureSite::Armed);
    let (mut operation, mut oracle) = (None, "fixture");
    let result = panic::catch_unwind(AssertUnwindSafe(|| {
        replay(&mut |op, check| {
            operation = op.as_ref().map(mem::discriminant);
            oracle = check;
        });
    }));
    let capture = ASSERTION_SITE.replace(CaptureSite::Idle);
    let payload = result.err()?;
    let site = match capture {
        CaptureSite::Recorded(site) => site,
        _ => None,
    };
    let message = payload
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| payload.downcast_ref::<&str>().copied())
        .unwrap_or("non-string panic payload");
    Some(Failure {
        tag: AssertionTag {
            oracle,
            operation,
            site,
        },
        message: message.to_owned(),
    })
}

fn shrink<'a>(
    program: &[DecodedOp<'a>],
    tag: &AssertionTag,
    replay: impl Fn(&[DecodedOp<'_>]) -> Option<Failure>,
) -> Vec<DecodedOp<'a>> {
    ddmin(program, |candidate| {
        replay(candidate).is_some_and(|failure| failure.tag == *tag)
    })
    .expect("the original assertion must reproduce")
}

fn corpus_bytes(program: &[DecodedOp<'_>]) -> Vec<u8> {
    program
        .iter()
        .flat_map(|(_, bytes)| bytes.iter().copied())
        .collect()
}

#[test]
fn shrink_preserves_the_assertion_when_prefix_operations_change_its_values() {
    let program: Vec<_> = decoded_ops(&[0, 11, 1, 55, 2, 11]).collect();
    let replay = |program: &[DecodedOp<'_>]| {
        failure(|checking| {
            let mut x = 0;
            for &(op, _) in program {
                checking(Some(op), "layout");
                match op {
                    UiOp::Frame => x += 8,
                    UiOp::LayoutStyle(1) => {
                        assert!(x > 0, "unrelated assertion at coordinate {x}")
                    }
                    UiOp::LayoutStyle(2) => panic!("layout drift at coordinate {x}"),
                    _ => unreachable!(),
                }
            }
        })
    };
    let original = replay(&program).unwrap();
    let different = replay(&program[1..]).unwrap();
    assert_ne!(different.tag, original.tag);
    let minimized = shrink(&program, &original.tag, replay);
    let shrunk = replay(&minimized).unwrap();
    assert_eq!(shrunk.tag, original.tag);
    assert_ne!(shrunk.message, original.message);
    assert_eq!(corpus_bytes(&minimized), [55, 2]);
    assert_eq!(
        decode_ops(&corpus_bytes(&minimized)),
        [UiOp::LayoutStyle(2)]
    );
}

#[test]
fn arbitrary_programs_preserve_the_surface() {
    // SplitMix64 gives a repeatable stream with coverage across the entire byte domain.
    let mut state = 0x945c_608b_f8c3_178au64;
    for case in 0..24 {
        let bytes: [u8; 32] = std::array::from_fn(|_| {
            state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut word = state;
            word = (word ^ (word >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            word = (word ^ (word >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            (word ^ (word >> 31)) as u8
        });
        let program: Vec<_> = decoded_ops(&bytes).collect();
        let replay = |program: &[DecodedOp<'_>]| {
            failure(|checking| {
                run(program.iter().map(|&(op, _)| op), checking);
            })
        };
        if let Some(original) = replay(&program) {
            let minimized = shrink(&program, &original.tag, replay);
            let ops: Vec<_> = minimized.iter().map(|&(op, _)| op).collect();
            panic!(
                "case {case} failed {:?}\n{}\nminimized operations: {ops:#?}\nshrunk corpus bytes: {:?}\noriginal input bytes: {bytes:?}",
                original.tag,
                original.message,
                corpus_bytes(&minimized),
            );
        }
    }
}
