//! Replay a compiled fixture with public source values and the original injected timeline.

use std::{collections::HashSet, sync::Arc, time::Duration};

use fret_core::{
    InputEvent, InputResponse, KeyCode, KeyStroke, SeatId,
    input::{PhysicalKey, ShortcutPlatform},
    semantics::SemanticsFlags,
};
use fret_data::{
    DataSnapshot, DataStore, MountId, PathOrigin, PathPrivacy, UiValue,
    patch::{CompiledModule, MountOptions},
};
use thiserror::Error;

use crate::{
    Frame, FretTester, TestError,
    golden::{CpuGoldenRenderer, GoldenError, RgbaImage},
};

#[derive(Debug, Error)]
pub enum TapeError {
    #[error("the tape requires a compiled @fret(1) module")]
    Asset,
    #[error(transparent)]
    Test(#[from] TestError),
    #[error(transparent)]
    Render(#[from] GoldenError),
    #[error("the tape has no writable public extern at that path")]
    Extern,
    #[error("replay frame {frame} at {at:?} differs from the recorded image")]
    Pixels { frame: usize, at: Duration },
}

/// In-memory reproduction of a compiled headless fixture. Its debug view omits the asset bytes.
#[derive(Clone)]
pub struct DeterministicTape {
    module: Arc<CompiledModule>,
    template: String,
    size: (f32, f32),
    initial: DataSnapshot,
    secret_externs: Vec<String>,
    entries: Vec<TapeEntry>,
}

impl std::fmt::Debug for DeterministicTape {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeterministicTape")
            .field("template", &self.template)
            .field("size", &self.size)
            .field("initial", &self.initial)
            .field("entries", &self.entries)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone)]
pub struct TapeEntry {
    pub at: Duration,
    pub delta: TapeDelta,
}

#[derive(Debug, Clone)]
pub enum TapeDelta {
    Input(InputEvent),
    Extern {
        path: String,
        value: UiValue,
    },
    Frame {
        dt: Duration,
        pixel_fingerprint: u64,
    },
}

#[derive(Debug)]
pub struct TapeReplay {
    pub frames: usize,
    pub final_image: Option<RgbaImage>,
}

/// Drives a public reproduction. Private editor text and external file paths are discarded
/// before dispatch so the recorded frame can be reproduced from the sanitized seed.
#[derive(Debug)]
pub struct TapeRecorder {
    tape: DeterministicTape,
    ui: FretTester,
    renderer: CpuGoldenRenderer,
    private_preedit: bool,
    public_keys: HashSet<TextKey>,
}

#[derive(Debug, PartialEq, Eq, Hash)]
enum TextKey {
    Physical(PhysicalKey),
    Logical(KeyCode),
}

impl TextKey {
    fn of(stroke: &KeyStroke) -> Option<Self> {
        use KeyCode::*;
        if matches!(
            stroke.key,
            Character(_)
                | Dead(_)
                | Unidentified
                | Space
                | Numpad0
                | Numpad1
                | Numpad2
                | Numpad3
                | Numpad4
                | Numpad5
                | Numpad6
                | Numpad7
                | Numpad8
                | Numpad9
                | NumpadAdd
                | NumpadSubtract
                | NumpadMultiply
                | NumpadDivide
                | NumpadDecimal
        ) {
            return Some(match stroke.physical_key {
                Some(key) => Self::Physical(key),
                None => Self::Logical(stroke.key.clone()),
            });
        }
        None
    }
}

impl TapeRecorder {
    pub fn new(
        module: Arc<CompiledModule>,
        template: &str,
        size: (f32, f32),
        store: DataStore,
    ) -> Result<Self, TapeError> {
        if module.fretb_bytes().is_none() {
            return Err(TapeError::Asset);
        }
        // Mount first to check the compiled extern contracts against the caller's seed.
        let admitted = FretTester::mount_compiled(
            Arc::clone(&module),
            template,
            size,
            store,
            tape_mount_options(),
        )?;
        let initial = admitted.store.snapshot();
        let secret_externs = module
            .manifest(template)
            .map_err(TestError::from)?
            .read_paths
            .into_iter()
            .map(|entry| entry.name)
            .filter(|name| {
                admitted
                    .store
                    .find_path(name)
                    .is_some_and(|path| admitted.store.privacy(path) == Some(PathPrivacy::Secret))
            })
            .map(|name| name.to_string())
            .collect::<Vec<_>>();
        drop(admitted);
        let ui = mount_public(
            Arc::clone(&module),
            template,
            size,
            &initial,
            &secret_externs,
        )?;
        Ok(Self {
            tape: DeterministicTape {
                module,
                template: template.to_owned(),
                size,
                initial,
                secret_externs,
                entries: Vec::new(),
            },
            ui,
            renderer: CpuGoldenRenderer::default(),
            private_preedit: false,
            public_keys: HashSet::new(),
        })
    }

    pub fn tester(&self) -> &FretTester {
        &self.ui
    }

    /// A rejected private payload is neither retained nor sent to the recording surface.
    pub fn dispatch(&mut self, input: InputEvent) -> Option<InputResponse> {
        let hidden = self
            .ui
            .tree
            .focused_for_seat(SeatId::PRIMARY)
            .and_then(|node| self.ui.tree.semantic_node(node))
            .is_some_and(|sem| {
                sem.flags.intersects(
                    SemanticsFlags::SECRET
                        | SemanticsFlags::AGENT_HIDDEN
                        | SemanticsFlags::DEBUG_OVERLAY,
                )
            });
        match &input {
            InputEvent::ExternalFileHover { .. }
            | InputEvent::ExternalFileDrop { .. }
            | InputEvent::ExternalFileLeave => return None,
            InputEvent::ImePreedit { .. } => {
                self.private_preedit = hidden;
                if hidden {
                    return None;
                }
            }
            InputEvent::TextCommit(_) => {
                if hidden | std::mem::take(&mut self.private_preedit) {
                    return None;
                }
            }
            InputEvent::KeyDown { stroke, .. } => {
                if let Some(key) = TextKey::of(stroke) {
                    if hidden {
                        self.public_keys.remove(&key);
                        return None;
                    }
                    self.public_keys.insert(key);
                }
            }
            InputEvent::KeyUp { stroke } => {
                // A key pressed in a private editor can be released after focus moves.
                if let Some(key) = TextKey::of(stroke)
                    && (!self.public_keys.remove(&key) || hidden)
                {
                    return None;
                }
            }
            InputEvent::WindowFocus(false) => self.public_keys.clear(),
            _ => {}
        }
        let response = self.ui.dispatch(input.clone());
        self.push(TapeDelta::Input(input));
        Some(response)
    }

    /// Changes a typed public host source using the same admission rules as replay.
    pub fn set_extern(&mut self, path: &str, value: UiValue) -> Result<bool, TapeError> {
        let changed = write_extern(&mut self.ui.store, path, value.clone())?;
        if changed {
            self.push(TapeDelta::Extern {
                path: path.to_owned(),
                value,
            });
        }
        Ok(changed)
    }

    pub fn pump(&mut self, dt: Duration) -> Result<(Frame, RgbaImage), TapeError> {
        let frame = self.ui.pump(dt)?;
        let image = self.renderer.capture(&self.ui)?.image;
        self.push(TapeDelta::Frame {
            dt,
            pixel_fingerprint: fingerprint(&image),
        });
        Ok((frame, image))
    }

    pub fn finish(self) -> DeterministicTape {
        self.tape
    }

    fn push(&mut self, delta: TapeDelta) {
        self.tape.entries.push(TapeEntry {
            at: self.ui.elapsed(),
            delta,
        });
    }
}

impl DeterministicTape {
    pub fn initial_state(&self) -> &DataSnapshot {
        &self.initial
    }

    pub fn entries(&self) -> &[TapeEntry] {
        &self.entries
    }

    /// Re-mounts the compiled asset and checks every recorded software-rendered checkpoint.
    pub fn replay(&self) -> Result<TapeReplay, TapeError> {
        let mut ui = mount_public(
            Arc::clone(&self.module),
            &self.template,
            self.size,
            &self.initial,
            &self.secret_externs,
        )?;
        let mut renderer = CpuGoldenRenderer::default();
        let mut frames = 0;
        let mut final_image = None;
        for entry in &self.entries {
            match &entry.delta {
                TapeDelta::Input(event) => {
                    ui.dispatch(event.clone());
                }
                TapeDelta::Extern { path, value } => {
                    write_extern(&mut ui.store, path, value.clone())?;
                }
                TapeDelta::Frame {
                    dt,
                    pixel_fingerprint,
                } => {
                    ui.pump(*dt)?;
                    let image = renderer.capture(&ui)?.image;
                    frames += 1;
                    if fingerprint(&image) != *pixel_fingerprint {
                        return Err(TapeError::Pixels {
                            frame: frames,
                            at: entry.at,
                        });
                    }
                    final_image = Some(image);
                }
            }
        }
        Ok(TapeReplay {
            frames,
            final_image,
        })
    }
}

fn tape_mount_options() -> MountOptions {
    MountOptions {
        namespace: Some(MountId("fret-test::tape".into())),
        ..MountOptions::default()
    }
}

fn mount_public(
    module: Arc<CompiledModule>,
    template: &str,
    size: (f32, f32),
    initial: &DataSnapshot,
    secret_externs: &[String],
) -> Result<FretTester, TestError> {
    let mut store = DataStore::new();
    store.hydrate(initial);
    // A v1 extern only binds to a registered host path with matching privacy.
    for name in secret_externs {
        let path = store.path(name);
        let _ = store.set_privacy(path, PathPrivacy::Secret);
    }
    let mut ui = FretTester::mount_compiled(module, template, size, store, tape_mount_options())?;
    ui.store.hydrate(initial);
    ui.tree.set_shortcut_platform(ShortcutPlatform::Control);
    Ok(ui)
}

fn write_extern(store: &mut DataStore, path: &str, value: UiValue) -> Result<bool, TapeError> {
    let id = store.find_path(path).ok_or(TapeError::Extern)?;
    if store.origin(id) != Some(PathOrigin::Host)
        || !store.is_host_source(id)
        || store.is_diagnostic_redacted(id)
    {
        return Err(TapeError::Extern);
    }
    if store.get(id) == Some(&value) {
        return Ok(false);
    }
    store
        .set(id, value)
        .then_some(true)
        .ok_or(TapeError::Extern)
}

fn fingerprint(image: &RgbaImage) -> u64 {
    const OFFSET: u64 = 14_695_981_039_346_656_037;
    const PRIME: u64 = 1_099_511_628_211;
    image
        .size()
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .chain(image.bytes().iter().copied())
        .fold(OFFSET, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(PRIME)
        })
}
