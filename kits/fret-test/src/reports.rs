use std::{
    collections::HashMap,
    fmt::Write as _,
    io::{self, Write},
    num::NonZeroU32,
    path::Path,
    time::Duration,
};

use crate::{Frame, FretTester, TestError};

/// A virtual frame interval. Consecutive steps at the same rate carry fractional nanoseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dt {
    Fixed(Duration),
    Hz(NonZeroU32),
}

impl Dt {
    pub const fn hz_240() -> Self {
        Self::Hz(NonZeroU32::new(240).unwrap())
    }

    fn interval(self, remainder: &mut u32) -> Duration {
        match self {
            Self::Fixed(dt) => dt,
            Self::Hz(rate) => {
                let divisor = u64::from(rate.get());
                let numerator = 1_000_000_000 + u64::from(*remainder);
                *remainder = (numerator % divisor) as u32;
                Duration::from_nanos(numerator / divisor)
            }
        }
    }
}

impl From<Duration> for Dt {
    fn from(dt: Duration) -> Self {
        Self::Fixed(dt)
    }
}

/// Deterministic work sampled during a batch of frame pumps.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WorkCounts {
    /// The atomic mount publication API currently keeps its binding counters internal.
    pub bindings_evaluated: Option<usize>,
    /// The cascade does not currently publish a recomputation counter.
    pub style_recomputes: Option<usize>,
    pub layout_passes: usize,
    /// `None` indicates that the configured shape trace overflowed.
    pub text_shapes: Option<usize>,
    pub paint_extractions: usize,
    /// Peak retained draw command count per frame, including state commands.
    pub draw_cmds: usize,
    /// Allocations on the calling thread while pumping, with the `allocations` feature.
    pub warm_heap_allocs: Option<u64>,
}

#[derive(Debug, Clone, Copy)]
pub struct FrameSteps {
    pub last: Frame,
    pub work: WorkCounts,
}

impl FretTester {
    /// Advances interaction and motion using the same virtual intervals, including cached frames.
    /// Warm the surface before calling this method for a steady-state allocation budget.
    pub fn step_frames(&mut self, n: usize, dt: impl Into<Dt>) -> Result<FrameSteps, TestError> {
        let dt = dt.into();
        if n == 0 || dt.interval(&mut 0).is_zero() {
            return Err(TestError::Clock);
        }
        if self.reshape_sample.is_none() {
            self.track_text_reshapes(4096);
        }
        if self.step_phase.0 != dt {
            self.step_phase = (dt, 0);
        }
        let mut step = || -> Result<FrameSteps, TestError> {
            let mut work = WorkCounts {
                text_shapes: Some(0),
                ..WorkCounts::default()
            };
            let mut last = None;
            for _ in 0..n {
                let interval = dt.interval(&mut self.step_phase.1);
                let frame = self.pump(interval)?;
                work.layout_passes += frame.stats.layout_passes;
                work.paint_extractions += usize::from(frame.repainted);
                work.draw_cmds = work.draw_cmds.max(frame.stats.draw_commands);
                work.text_shapes = work.text_shapes.and_then(|count| {
                    (!self.reshape_tracking_overflowed())
                        .then_some(count + self.reshaped_nodes().len())
                });
                last = Some(frame);
            }
            Ok(FrameSteps {
                last: last.ok_or(TestError::Clock)?,
                work,
            })
        };
        #[cfg(feature = "allocations")]
        {
            let (result, allocations) = crate::measure_allocations(&mut step);
            let mut result: FrameSteps = result?;
            result.work.warm_heap_allocs = Some(allocations);
            Ok(result)
        }
        #[cfg(not(feature = "allocations"))]
        step()
    }

    /// Stable, half-pixel layout boxes in retained order. Paths, IDs, and labels use public semantics.
    pub fn dump_layout_boxes(&self) -> String {
        let snapshot = self.snapshot();
        let mut depths = HashMap::new();
        let mut output = String::new();
        for node in snapshot.nodes {
            let depth =
                if node.id == self.root || self.tree.layer_surface(node.id) == Some(self.root) {
                    0
                } else if let Some(depth) = node.parent.and_then(|parent| depths.get(&parent)) {
                    *depth + 1
                } else {
                    continue;
                };
            depths.insert(node.id, depth);
            let bounds = self.tree.bounds(node.id).unwrap_or_default();
            let [x, y, w, h] = [bounds.x, bounds.y, bounds.width, bounds.height].map(|value| {
                let quantized = (f64::from(value) * 2.0).round() * 0.5;
                quantized + 0.0
            });
            let indent = depth * 2;
            let _ = write!(output, "{:indent$}{:?}", "", node.semantics.role);
            if !node
                .semantics
                .flags
                .contains(fret_core::semantics::SemanticsFlags::SECRET)
            {
                for (field, value) in [
                    ("key", node.key.as_deref()),
                    ("id", node.semantics.test_id.as_deref()),
                    ("label", node.semantics.label.as_deref()),
                ] {
                    if let Some(value) = value {
                        let _ = write!(output, " {field}={value:?}");
                    }
                }
            }
            let _ = writeln!(output, " [{x:.1}, {y:.1}, {w:.1}, {h:.1}]");
        }
        output
    }

    /// Matches a plain-text layout fixture. `FRET_UPDATE_GOLDENS=1` replaces the fixture.
    pub fn assert_layout_snapshot(&self, path: &Path) -> Result<(), TestError> {
        let actual = self.dump_layout_boxes();
        if std::env::var_os("FRET_UPDATE_GOLDENS").as_deref() == Some(std::ffi::OsStr::new("1")) {
            std::fs::write(path, actual)?;
        } else if std::fs::read(path)? != actual.as_bytes() {
            return Err(TestError::LayoutSnapshot(path.to_path_buf()));
        }
        Ok(())
    }
}

/// Asserts a zero-allocation measured phase. Enable the `allocations` feature to sample it.
#[macro_export]
macro_rules! assert_zero_heap_alloc {
    ($work:expr $(,)?) => {
        assert_eq!(
            $work
                .warm_heap_allocs
                .expect("allocation measurement requires the allocations feature"),
            0,
            "heap allocations"
        )
    };
}

/// Asserts the exact number of layout passes in a measured phase.
#[macro_export]
macro_rules! assert_relayout_count {
    ($work:expr, $expected:expr $(,)?) => {
        assert_eq!($work.layout_passes, $expected, "layout passes")
    };
}

/// Caps the draw command count of each measured frame.
#[macro_export]
macro_rules! assert_draw_calls {
    ($work:expr, $limit:expr $(,)?) => {{
        let actual = $work.draw_cmds;
        let limit = $limit;
        assert!(actual <= limit, "{actual} draw commands exceed {limit}");
    }};
}

#[derive(Debug, Clone, Copy)]
pub struct JUnitCase<'a> {
    pub name: &'a str,
    pub duration: Duration,
    pub failure: Option<&'a str>,
}

/// Writes XML to the supplied destination when the caller's arguments include `--junit`.
/// The caller supplies elapsed times, allowing deterministic reports in a headless runner.
pub fn write_junit_if_requested(
    args: impl IntoIterator<Item = impl AsRef<str>>,
    output: impl Write,
    suite: &str,
    cases: &[JUnitCase<'_>],
) -> io::Result<bool> {
    if !args.into_iter().any(|arg| arg.as_ref() == "--junit") {
        return Ok(false);
    }
    write_junit(output, suite, cases)?;
    Ok(true)
}

pub fn write_junit(mut output: impl Write, suite: &str, cases: &[JUnitCase<'_>]) -> io::Result<()> {
    let suite = escape_xml(suite);
    let failures = cases.iter().filter(|case| case.failure.is_some()).count();
    let time = cases
        .iter()
        .map(|case| case.duration.as_secs_f64())
        .sum::<f64>();
    writeln!(output, "<?xml version=\"1.0\" encoding=\"UTF-8\"?>")?;
    writeln!(
        output,
        "<testsuite name=\"{suite}\" tests=\"{}\" failures=\"{failures}\" time=\"{time:.9}\">",
        cases.len()
    )?;
    for case in cases {
        let name = escape_xml(case.name);
        let time = case.duration.as_secs_f64();
        write!(
            output,
            "  <testcase classname=\"{suite}\" name=\"{name}\" time=\"{time:.9}\""
        )?;
        if let Some(failure) = case.failure {
            let failure = escape_xml(failure);
            writeln!(output, "><failure message=\"{failure}\"/></testcase>")?;
        } else {
            writeln!(output, "/>")?;
        }
    }
    writeln!(output, "</testsuite>")
}

fn escape_xml(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            '\t' => escaped.push_str("&#x9;"),
            '\n' => escaped.push_str("&#xA;"),
            '\r' => escaped.push_str("&#xD;"),
            '\0'..='\u{1f}' | '\u{fffe}' | '\u{ffff}' => escaped.push('\u{fffd}'),
            _ => escaped.push(c),
        }
    }
    escaped
}
