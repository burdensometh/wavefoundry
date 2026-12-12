//! Locate the earliest confirmable waveform difference between two archives.
//!
//! The two archives may use different block grids.  Their decoded blocks are
//! merged by absolute tick span exactly like [`super::hunks`]: every merged
//! segment is the intersection of the current left and right blocks and is
//! bounded by a frame boundary on at least one side.  Within a segment all
//! selected lanes are compared logically.  Segments are visited in absolute
//! time order, and lanes are ordered by the left archive's original physical
//! schema order, so the first mismatch found in the first non-equal segment is
//! the globally earliest difference keyed by `(absolute tick, original lane)`.
//!
//! Reading stops as soon as that difference is confirmed: only the two blocks
//! covering the answer segment have been read on each side, and no later block
//! is touched.  If a frame is missing, truncated, or fails its frame or lane
//! checksum before the answer is established, the report carries
//! [`FirstDiffOutcome::Undetermined`] together with the verified frontier and
//! the failure instead of producing a guess.  When the complete requested range
//! is scanned and every intersection agrees, the outcome is
//! [`FirstDiffOutcome::Equal`].
//!
//! The full-window [`super::compare`] entry point is unchanged and remains the
//! exhaustive comparison.

use crate::channel::{run_intersections, Span, State};
use crate::index::{Archive, ReadWork};
use crate::window::{DecodedBlock, LaneSelection, WindowSweep};
use crate::{Error, Result};
use std::fmt;
use std::io::{Read, Seek};

/// One confirmed earliest mismatch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FirstDifference {
    /// First absolute tick of the differing fragment.
    pub tick: u64,
    /// Position of the lane in [`FirstDiffReport::names`] (canonical order).
    pub lane: usize,
    /// Index of the lane in the left archive's original physical schema.
    pub original_lane: usize,
    /// Matched lane name (stable across the two archives).
    pub lane_name: String,
    /// Exact half-open fragment over which the two recorded states differ.
    ///
    /// The fragment is clipped to the merged segment already decoded on both
    /// sides; its start is the locator's absolute tick and its end is the next
    /// jointly available frame boundary.
    pub span: Span,
    pub left: State,
    pub right: State,
    /// Left physical block that supplied the fragment.
    pub left_block: u32,
    /// Right physical block that supplied the fragment.
    pub right_block: u32,
}

/// Which side or alignment step could not be verified.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScanSide {
    Left,
    Right,
    Alignment,
}

impl fmt::Display for ScanSide {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Left => "left",
            Self::Right => "right",
            Self::Alignment => "alignment",
        })
    }
}

/// Why an earliest difference could not be established.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Undetermined {
    /// Absolute tick frontier: every tick in `[request.start, reached)` was
    /// compared and confirmed equal before the failure.
    pub reached: u64,
    pub side: ScanSide,
    /// Block number whose read or decode failed, when known.
    pub block: Option<u32>,
    /// Stable [`Error::code`] of the captured failure.
    pub code: &'static str,
    pub reason: String,
    /// Process exit code corresponding to the captured failure.
    pub exit_code: i32,
}

/// The three possible conclusions of an earliest-difference scan.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FirstDiffOutcome {
    /// The earliest confirmable difference; later blocks were not read.
    Difference(FirstDifference),
    /// The whole requested span was verified equal on every selected lane.
    Equal(Span),
    /// A missing/invalid frame or an alignment gap prevented a conclusion.
    Undetermined(Undetermined),
}

impl FirstDiffOutcome {
    pub fn difference(&self) -> Option<&FirstDifference> {
        match self {
            Self::Difference(difference) => Some(difference),
            _ => None,
        }
    }

    pub fn equal_span(&self) -> Option<Span> {
        match self {
            Self::Equal(span) => Some(*span),
            _ => None,
        }
    }

    pub fn undetermined(&self) -> Option<&Undetermined> {
        match self {
            Self::Undetermined(value) => Some(value),
            _ => None,
        }
    }
}

/// Result of a bounded earliest-difference scan.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FirstDiffReport {
    pub span: Span,
    /// Compared lane names in original (left schema) physical order.
    pub names: Vec<String>,
    /// Physical indices in the left schema corresponding to [`Self::names`].
    pub original_indices: Vec<usize>,
    pub outcome: FirstDiffOutcome,
    /// Blocks and bytes actually read on the left (frozen at stop/failure).
    pub left_work: ReadWork,
    /// Blocks and bytes actually read on the right (frozen at stop/failure).
    pub right_work: ReadWork,
}

fn failure_report(
    span: Span,
    names: Vec<String>,
    original_indices: Vec<usize>,
    reached: u64,
    side: ScanSide,
    block: Option<u32>,
    error: Error,
    left_work: ReadWork,
    right_work: ReadWork,
) -> FirstDiffReport {
    let outcome = FirstDiffOutcome::Undetermined(Undetermined {
        reached,
        side,
        block,
        code: error.code(),
        reason: error.to_string(),
        exit_code: error.exit_code(),
    });
    FirstDiffReport { span, names, original_indices, outcome, left_work, right_work }
}

fn step_block<R: Read + Seek>(sweep: &mut WindowSweep<'_, R>) -> Result<Option<DecodedBlock>> {
    sweep.next().transpose()
}

/// Find the earliest mismatch inside one jointly decoded merged segment.
///
/// The candidate key is `(absolute start tick, original lane index)`; scanning
/// every lane in the already-loaded segment is what makes the answer correct
/// even when a higher-order lane changes earlier in time than a lower-order
/// lane.
fn earliest_in_segment(
    names: &[String],
    original_indices: &[usize],
    left: &DecodedBlock,
    right: &DecodedBlock,
    overlap: Span,
) -> Result<Option<FirstDifference>> {
    let mut best: Option<FirstDifference> = None;
    for (position, ((left_lane, right_lane), &original_lane)) in left
        .lanes
        .iter()
        .zip(right.lanes.iter())
        .zip(original_indices.iter())
        .enumerate()
    {
        let clipped_left = left_lane.slice(overlap)?;
        let clipped_right = right_lane.slice(overlap)?;
        for part in run_intersections(&clipped_left, &clipped_right) {
            if part.left == part.right {
                continue;
            }
            let candidate = FirstDifference {
                tick: part.span.start(),
                lane: position,
                original_lane,
                lane_name: names[position].clone(),
                span: part.span,
                left: part.left,
                right: part.right,
                left_block: left.number,
                right_block: right.number,
            };
            let replaces = best.as_ref().map_or(true, |prior| {
                (candidate.tick, candidate.original_lane)
                    < (prior.tick, prior.original_lane)
            });
            if replaces {
                best = Some(candidate);
            }
        }
    }
    Ok(best)
}

/// Locate the earliest confirmable waveform difference over `span`.
///
/// Lanes are matched by stable name and reported in the left archive's
/// original physical order.  Unlike [`super::compare`], this never decodes the
/// whole window when a difference exists: it stops at the first segment that
/// contains a mismatch.  Scan failures become
/// [`FirstDiffOutcome::Undetermined`]; only request/schema setup errors
/// (clock mismatch, unknown lane, span outside the archive) are returned as
/// `Err`.
pub fn first_difference<L, R>(
    left: &mut Archive<L>,
    right: &mut Archive<R>,
    span: Span,
    selection: &LaneSelection,
) -> Result<FirstDiffReport>
where
    L: Read + Seek,
    R: Read + Seek,
{
    if left.header().schema().clock() != right.header().schema().clock() {
        return Err(Error::conflict("first-diff requires the same clock rate"));
    }

    // Validate the requested names against the left schema (unknown or
    // duplicated names are usage errors), then canonicalize to the left
    // archive's original physical lane order.  The same ordered name list is
    // resolved independently on the right, so physical lane numbers may differ
    // between the two archives.
    let mut original_indices = selection.choose(left.header().schema())?;
    original_indices.sort_unstable();
    let names = original_indices
        .iter()
        .map(|&index| left.header().schema().names()[index].clone())
        .collect::<Vec<_>>();
    let matched = LaneSelection::Names(names.clone());

    let mut left_sweep = WindowSweep::open(left, span, &matched)?;
    let mut right_sweep = WindowSweep::open(right, span, &matched)?;

    let left_first_number = left_sweep.peek_number();
    let mut left_block = match step_block(&mut left_sweep) {
        Ok(block) => block,
        Err(error) => {
            return Ok(failure_report(
                span, names, original_indices, span.start(), ScanSide::Left,
                left_first_number, error, left_sweep.work(), right_sweep.work(),
            ));
        }
    };
    let right_first_number = right_sweep.peek_number();
    let mut right_block = match step_block(&mut right_sweep) {
        Ok(block) => block,
        Err(error) => {
            return Ok(failure_report(
                span, names, original_indices, span.start(), ScanSide::Right,
                right_first_number, error, left_sweep.work(), right_sweep.work(),
            ));
        }
    };

    let mut next = span.start();

    loop {
        let (current_left, current_right) = match (left_block, right_block) {
            (Some(a), Some(b)) => (a, b),
            (None, None) => break,
            (None, Some(_)) | (Some(_), None) => {
                return Ok(failure_report(
                    span, names, original_indices, next, ScanSide::Alignment, None,
                    Error::format("one archive did not cover the requested window"),
                    left_sweep.work(), right_sweep.work(),
                ));
            }
        };

        let overlap = match current_left
            .span
            .intersection(current_right.span)
            .filter(|section| section.start() == next)
        {
            Some(overlap) => overlap,
            None => {
                return Ok(failure_report(
                    span, names, original_indices, next, ScanSide::Alignment, None,
                    Error::format(format!(
                        "difference inputs have a time gap at absolute tick {next}"
                    )),
                    left_sweep.work(), right_sweep.work(),
                ));
            }
        };

        match earliest_in_segment(&names, &original_indices, &current_left, &current_right, overlap)
        {
            Ok(Some(difference)) => {
                return Ok(FirstDiffReport {
                    span,
                    names,
                    original_indices,
                    outcome: FirstDiffOutcome::Difference(difference),
                    left_work: left_sweep.work(),
                    right_work: right_sweep.work(),
                });
            }
            Ok(None) => {}
            Err(error) => {
                return Ok(failure_report(
                    span, names, original_indices, overlap.start(), ScanSide::Alignment, None,
                    error, left_sweep.work(), right_sweep.work(),
                ));
            }
        }

        let left_finished = current_left.span.end() == overlap.end();
        let right_finished = current_right.span.end() == overlap.end();
        next = overlap.end();

        left_block = if left_finished {
            let number = left_sweep.peek_number();
            match step_block(&mut left_sweep) {
                Ok(block) => block,
                Err(error) => {
                    return Ok(failure_report(
                        span, names, original_indices, next, ScanSide::Left, number, error,
                        left_sweep.work(), right_sweep.work(),
                    ));
                }
            }
        } else {
            Some(current_left)
        };

        right_block = if right_finished {
            let number = right_sweep.peek_number();
            match step_block(&mut right_sweep) {
                Ok(block) => block,
                Err(error) => {
                    return Ok(failure_report(
                        span, names, original_indices, next, ScanSide::Right, number, error,
                        left_sweep.work(), right_sweep.work(),
                    ));
                }
            }
        } else {
            Some(current_right)
        };
    }

    if next != span.end() {
        return Ok(failure_report(
            span, names, original_indices, next, ScanSide::Alignment, None,
            Error::format("difference inputs did not cover the requested window"),
            left_sweep.work(), right_sweep.work(),
        ));
    }

    Ok(FirstDiffReport {
        span,
        names,
        original_indices,
        outcome: FirstDiffOutcome::Equal(span),
        left_work: left_sweep.work(),
        right_work: right_sweep.work(),
    })
}
