//! Runs a control contract against independently authored skins, input devices, and surface changes.
//!
//! Each cell starts with its own mounted surface and uses a caller-driven frame clock. Drivers
//! resolve logical endpoints through the fixture at the time of input, including after a reload.

#![forbid(unsafe_code)]

pub mod drivers;
pub mod harness;
#[cfg(feature = "cpu-golden")]
pub mod pages;
pub mod suites;

mod accesskit;
mod oracles;

pub use harness::{MatrixSession, MemoryFixtureAssets};

use std::{
    any::Any,
    ops::BitOr,
    panic::{AssertUnwindSafe, catch_unwind},
    time::Duration,
};

use fret_core::SeatId;
use fret_data::{DataStore, patch::CustomTagSpec};
use thiserror::Error;

use crate::TestError;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkinVariant {
    Official,
    MinimalAlt,
    RenamedThirdParty,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Modality {
    Mouse,
    Keyboard,
    Touch,
    Gamepad(SeatId),
    AccessKit,
    MultiSeat { primary: SeatId, secondary: SeatId },
}

impl Modality {
    /// The acting seat for a single-target driver.
    pub fn seat(self) -> SeatId {
        match self {
            Self::Gamepad(seat) | Self::MultiSeat { primary: seat, .. } => seat,
            _ => SeatId::PRIMARY,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Perturbation {
    Baseline,
    Rtl,
    HighContrast,
    ReducedMotion,
    TextScale2x,
    WindowBlur,
    MidGestureHotReload,
}

impl Perturbation {
    fn needs_checkpoint(self) -> bool {
        matches!(self, Self::WindowBlur | Self::MidGestureHotReload)
    }
}

/// Independently selectable audits for each presented frame of a step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OracleMask(u8);

impl OracleMask {
    pub const NONE: Self = Self(0);
    pub const FOCUS_SCOPE: Self = Self(1 << 0);
    pub const ACCESS_KIT: Self = Self(1 << 1);
    pub const TRANSACTIONS: Self = Self(1 << 2);
    pub const QUIESCENCE: Self = Self(1 << 3);
    pub const RETAINED_TOPOLOGY: Self = Self(1 << 4);
    pub const ALL: Self = Self((1 << 5) - 1);

    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    pub const fn without(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }
}

impl BitOr for OracleMask {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct StepOracles {
    pub mask: OracleMask,
    pub frame_step: Duration,
    /// Maximum frames per interaction, including the first presentation.
    pub frame_budget: usize,
}

impl Default for StepOracles {
    fn default() -> Self {
        Self {
            mask: OracleMask::ALL,
            frame_step: Duration::from_millis(16),
            frame_budget: 64,
        }
    }
}

/// A skin's location for an endpoint named by a contract.
#[derive(Clone, Copy, Debug)]
pub enum Locator<'a> {
    TestId(&'a str),
    Key(&'a str),
    /// A singleton private part on a Base controller identified by its retained key.
    Part {
        owner_key: &'a str,
        part: &'static str,
    },
    /// A repeated part selected by its authored item key, encoded with [`fret_base::RowKey::focus_key`].
    ItemPart {
        owner_key: &'a str,
        part: &'static str,
        item_key: &'a str,
    },
    /// A repeated part selected by zero-based mount order on a Base controller.
    NthPart {
        owner_key: &'a str,
        part: &'static str,
        index: usize,
    },
    /// A mounted virtual row on a `tree_view` controller identified by its logical row key.
    TreeRow {
        owner_key: &'a str,
        row_key: &'a str,
    },
    /// A unique mounted Base controller matched by key, test-id, or canonical control tag.
    Control(&'a str),
}

/// Sources and runtime descriptors for one skin. Logical endpoint names are shared by suites.
#[derive(Clone, Copy, Debug)]
pub struct SkinFixture<'a> {
    pub variant: SkinVariant,
    entry: &'a str,
    template: &'a str,
    size: (f32, f32),
    assets: MemoryFixtureAssets<'a>,
    locators: &'a [(&'a str, Locator<'a>)],
    reload: &'a [(&'a str, &'a str)],
    custom_tags: &'a [CustomTagSpec],
    store: fn() -> DataStore,
}

impl<'a> SkinFixture<'a> {
    pub fn new(
        variant: SkinVariant,
        entry: &'a str,
        template: &'a str,
        size: (f32, f32),
        assets: MemoryFixtureAssets<'a>,
        locators: &'a [(&'a str, Locator<'a>)],
    ) -> Self {
        Self {
            variant,
            entry,
            template,
            size,
            assets,
            locators,
            reload: &[],
            custom_tags: &[],
            store: DataStore::new,
        }
    }

    /// Supplies replacement bytes for the in-place reload, usually for one source module.
    #[must_use]
    pub fn with_reload(mut self, files: &'a [(&'a str, &'a str)]) -> Self {
        self.reload = files;
        self
    }

    /// Registers additional third-party authored tags alongside Base's canonical descriptors.
    #[must_use]
    pub fn with_custom_tags(mut self, tags: &'a [CustomTagSpec]) -> Self {
        self.custom_tags = tags;
        self
    }

    /// Creates independent host data for every matrix cell.
    #[must_use]
    pub fn with_store(mut self, store: fn() -> DataStore) -> Self {
        self.store = store;
        self
    }
}

#[derive(Clone, Copy, Debug)]
pub struct MatrixConfig<'a> {
    pub modalities: &'a [Modality],
    pub perturbations: &'a [Perturbation],
    pub oracles: StepOracles,
}

impl Default for MatrixConfig<'_> {
    fn default() -> Self {
        Self {
            modalities: &[Modality::Mouse, Modality::Keyboard, Modality::AccessKit],
            perturbations: &[Perturbation::Baseline],
            oracles: StepOracles::default(),
        }
    }
}

#[derive(Debug, Error)]
pub enum StepError {
    #[error(transparent)]
    Test(#[from] TestError),
    #[error("{0}")]
    Contract(String),
    #[error("{name} oracle: {detail}")]
    Oracle { name: &'static str, detail: String },
}

impl StepError {
    pub fn contract(message: impl Into<String>) -> Self {
        Self::Contract(message.into())
    }

    fn oracle(name: &'static str, detail: impl Into<String>) -> Self {
        Self::Oracle {
            name,
            detail: detail.into(),
        }
    }
}

#[derive(Debug, Error)]
#[error(
    "{case} [skin={skin:?}, modality={modality:?}, perturbation={perturbation:?}, step_index={step_index} ({step})] {source}"
)]
pub struct MatrixFailure {
    pub case: String,
    pub skin: SkinVariant,
    pub modality: Modality,
    pub perturbation: Perturbation,
    /// Zero denotes mount and initial presentation. Interaction steps start at one.
    pub step_index: usize,
    pub step: String,
    pub source: Box<StepError>,
}

#[derive(Debug)]
pub struct MatrixRunner<'a> {
    config: MatrixConfig<'a>,
}

impl<'a> MatrixRunner<'a> {
    pub fn new(config: MatrixConfig<'a>) -> Self {
        Self { config }
    }

    /// Runs the Cartesian product in fixture, modality, then perturbation order.
    /// Returns the number of cells that passed, or the first failure with its coordinates.
    pub fn run(
        &self,
        case: &str,
        fixtures: &[SkinFixture<'_>],
        mut contract: impl FnMut(&mut MatrixSession<'_>) -> Result<(), StepError>,
    ) -> Result<usize, MatrixFailure> {
        let mut passed = 0;
        for &fixture in fixtures {
            // Each cell mounts fresh state from the same immutable skin module.
            let mut compiled = None;
            for &modality in self.config.modalities {
                for &perturbation in self.config.perturbations {
                    let failure = |step_index, step: &str, error| MatrixFailure {
                        case: case.to_owned(),
                        skin: fixture.variant,
                        modality,
                        perturbation,
                        step_index,
                        step: step.to_owned(),
                        source: Box::new(error),
                    };
                    let mut session = catch_contract(|| {
                        MatrixSession::mount_cell(
                            fixture,
                            modality,
                            perturbation,
                            self.config.oracles,
                            &mut compiled,
                        )
                    })
                    .map_err(|error| failure(0, "mount", error))?;
                    catch_contract(|| contract(&mut session).and_then(|()| session.finish()))
                        .map_err(|error| {
                            failure(session.step_index(), session.step_name(), error)
                        })?;
                    passed += 1;
                }
            }
        }
        Ok(passed)
    }
}

fn catch_contract<T>(operation: impl FnOnce() -> Result<T, StepError>) -> Result<T, StepError> {
    catch_unwind(AssertUnwindSafe(operation))
        .map_err(|error| StepError::contract(panic_message(&*error)))?
}

fn panic_message(error: &(dyn Any + Send)) -> &str {
    error
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| error.downcast_ref::<&str>().copied())
        .unwrap_or("non-string panic payload")
}
