//! Rise-anchored pulse reconstruction for narrow query windows.
//!
//! A narrow window used to locate trigger pulses often shows only one high
//! fragment of a pulse. Membership in the window is therefore decided by the
//! pulse's **rising edge** (the start of its maximal High run) falling inside
//! the requested half-open `[start, end)` window; a high tail whose rise
//! happened before the window is not attributed to it.
//!
//! The closing falling edge is then recovered from the archive, including
//! ticks beyond the window end. The optional `outside` budget limits how many
//! ticks past the window end are verified. When masking or the capture end is
//! reached before a falling edge is observed, the pulse stays reported as
//! unconfirmed; when the budget stops first, the result carries
//! [`PulseStatus::BudgetLimit`] and the report flags the cap explicitly.

use super::LaneSelection;
use crate::channel::{Capture, Lane, Run, Span, State};
use crate::index::{Archive, ReadWork};
use crate::{Error, Result};
use std::io::{Read, Seek};

const MAX_PULSES: usize = 1_000_000;

/// How the closing edge of a reconstructed pulse was resolved.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PulseStatus {
    /// The High run is directly followed by Low: the falling edge at the
    /// shared boundary was observed and the full duration is known.
    Closed,
    /// High is directly followed by Masked before any Low run was seen: the
    /// falling edge may hide inside the masked interval, so closure is not
    /// confirmed.
    MaskedUnconfirmed,
    /// The capture range ended while the pulse was still high (or its closing
    /// boundary lay at the capture end): no falling edge was observed.
    CaptureEndUnconfirmed,
    /// The configured outside-window verification budget was exhausted before
    /// the closing edge (or a masking boundary) was observed.
    BudgetLimit,
}

impl PulseStatus {
    /// Compact machine token used by the CLI and external consumers.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::MaskedUnconfirmed => "unconfirmed-masked",
            Self::CaptureEndUnconfirmed => "unconfirmed-capture-end",
            Self::BudgetLimit => "unconfirmed-limit",
        }
    }

    /// Whether the falling edge was actually observed.
    pub fn is_closed(self) -> bool {
        self == Self::Closed
    }
}

/// One pulse attributed to a window by its rising edge.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Pulse {
    /// Index of the lane within the selected lane order.
    pub lane: usize,
    /// Absolute tick of the rising edge (start of the High run).
    pub rise: u64,
    /// Absolute tick of the observed falling edge when [`PulseStatus::Closed`].
    pub fall: Option<u64>,
    /// Reported pulse interval. When closed this is the exact
    /// `rise..fall`; otherwise it is the high interval verified so far
    /// (`rise..observed_end`).
    pub span: Span,
    /// `span.len()`, i.e. the reported duration in ticks.
    pub length: u64,
    /// Closure classification.
    pub status: PulseStatus,
}

/// Options for a rise-anchored pulse query.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PulseQuery {
    /// Minimum observed high duration; shorter High runs are omitted.
    pub minimum: u64,
    /// Maximum number of ticks beyond the window end to verify for the
    /// closing edge. `None` verifies through the end of the capture.
    pub outside: Option<u64>,
}

impl Default for PulseQuery {
    fn default() -> Self {
        Self { minimum: 1, outside: None }
    }
}

impl PulseQuery {
    pub fn new(minimum: u64, outside: Option<u64>) -> Result<Self> {
        if minimum == 0 {
            return Err(Error::invalid("minimum pulse length must be positive"));
        }
        Ok(Self { minimum, outside })
    }

    fn validate(self) -> Result<()> {
        if self.minimum == 0 {
            return Err(Error::invalid("minimum pulse length must be positive"));
        }
        Ok(())
    }

    /// Exclusive end of the verified evidence for `window` in a capture that
    /// ends at `capture_end`.
    pub fn horizon(self, window: Span, capture_end: u64) -> Result<u64> {
        match self.outside {
            Some(budget) => Ok(window
                .end()
                .checked_add(budget)
                .ok_or_else(|| Error::limit("outside-window verification budget overflows tick range"))?
                .min(capture_end)),
            None => Ok(capture_end),
        }
    }
}

/// Report of a rise-anchored pulse query.
#[derive(Debug)]
pub struct PulseReport {
    /// The narrow attribution window requested by the caller.
    pub window: Span,
    /// The full evidence span actually decoded (`window.start..horizon`).
    pub verified: Span,
    /// The configured outside-window budget, if any.
    pub outside_limit: Option<u64>,
    /// Absolute end of the archive capture.
    pub capture_end: u64,
    /// True when at least one pulse was stopped by the outside budget.
    pub limit_reached: bool,
    /// Selected lane names in the same order as [`Pulse::lane`] indexes.
    pub names: Vec<String>,
    /// Pulses sorted by `(rise, lane)`.
    pub pulses: Vec<Pulse>,
    pub work: ReadWork,
}

/// Classify every in-window rising edge of one lane against evidence ending at
/// `horizon`; `capture_end` distinguishes a real capture end from a budget
/// stop. The runs may be the complete logical lane or frame-stiched runs;
/// only boundaries strictly inside `[.., horizon)` count as observed.
fn analyze_lane(
    runs: &[Run],
    lane_index: usize,
    window: Span,
    horizon: u64,
    capture_end: u64,
    minimum: u64,
) -> Result<Vec<Pulse>> {
    let mut pulses = Vec::new();
    for (index, run) in runs.iter().enumerate() {
        if run.state != State::High {
            continue;
        }
        let rise = run.span.start();
        // Attribution rule: the rising edge itself must be inside the window.
        if !window.contains(rise) {
            continue;
        }
        let high_end = run.span.end();

        let (fall, status, reported_end) = match runs.get(index + 1) {
            // The closing boundary is present in the evidence only when the
            // following run's first tick is inside the verified range.
            Some(next) if next.state == State::Low && high_end < horizon => {
                (Some(high_end), PulseStatus::Closed, high_end)
            }
            Some(next) if next.state == State::Masked && high_end < horizon => {
                (None, PulseStatus::MaskedUnconfirmed, high_end)
            }
            _ => {
                // Still high at the verification horizon: either the budget
                // stopped early or the capture itself ended here.
                let observed_end = high_end.min(horizon);
                let status = if horizon >= capture_end {
                    PulseStatus::CaptureEndUnconfirmed
                } else {
                    PulseStatus::BudgetLimit
                };
                (None, status, observed_end)
            }
        };

        let span = Span::new(rise, reported_end)?;
        if span.len() < minimum {
            continue;
        }
        if pulses.len() == MAX_PULSES {
            return Err(Error::limit("pulse result exceeds output budget"));
        }
        pulses.push(Pulse { lane: lane_index, rise, fall, span, length: span.len(), status });
    }
    Ok(pulses)
}

/// Analyze an already decoded evidence capture. Its span end is the
/// verification horizon; `capture_end` is the end of the original archive
/// capture (which may lie beyond the evidence span when a budget is set).
pub fn analyze_capture(
    capture: &Capture,
    window: Span,
    capture_end: u64,
    minimum: u64,
) -> Result<Vec<Pulse>> {
    let horizon = capture.span().end();
    let mut pulses = Vec::new();
    for (lane_index, lane) in capture.lanes().iter().enumerate() {
        pulses.extend(analyze_lane(
            lane.runs(),
            lane_index,
            window,
            horizon,
            capture_end,
            minimum,
        )?);
    }
    pulses.sort_unstable_by_key(|pulse| (pulse.rise, pulse.lane));
    Ok(pulses)
}

/// Pure in-memory reconstruction over a complete parsed [`Capture`]. The
/// optional `outside` budget limits how far beyond `window.end()` the closing
/// edge may be verified; `None` scans to the capture end.
pub fn reconstruct_pulses(
    capture: &Capture,
    window: Span,
    minimum: u64,
    outside: Option<u64>,
) -> Result<Vec<Pulse>> {
    let query = PulseQuery::new(minimum, outside)?;
    let capture_end = capture.span().end();
    let horizon = query.horizon(window, capture_end)?;
    let mut pulses = Vec::new();
    for (lane_index, lane) in capture.lanes().iter().enumerate() {
        pulses.extend(analyze_lane(
            lane.runs(),
            lane_index,
            window,
            horizon,
            capture_end,
            minimum,
        )?);
    }
    pulses.sort_unstable_by_key(|pulse| (pulse.rise, pulse.lane));
    Ok(pulses)
}

/// Read the frames covering the attribution window plus the outside budget,
/// decode the selected lanes without clipping away boundary runs, stitch the
/// frame runs into logical lanes, and reconstruct rise-anchored pulses.
pub fn pulses<R: Read + Seek>(
    archive: &mut Archive<R>,
    window: Span,
    selection: &LaneSelection,
    query: PulseQuery,
) -> Result<PulseReport> {
    query.validate()?;
    let schema = archive.header().schema();
    let selected = selection.choose(schema)?;
    let names = selected.iter().map(|&index| schema.names()[index].clone()).collect();
    let capture_end = archive.header().span().end();

    // Validate the attribution window against the capture grid.
    archive.route(window)?;
    let horizon = query.horizon(window, capture_end)?;
    let verified = Span::new(window.start(), horizon)?;

    let first_block = archive
        .header()
        .block_at(window.start())
        .ok_or_else(|| Error::invalid(format!("window {window} starts outside capture")))?;
    let last_block = archive
        .header()
        .block_at(horizon - 1)
        .ok_or_else(|| Error::invalid(format!("verification range {verified} ends outside capture")))?;
    // One preceding block keeps a rising edge exactly on a block-aligned
    // window start attributable to the earlier (excluded) pulse.
    let first_block = first_block.saturating_sub(1);

    let mut work = ReadWork::default();
    let mut stitched: Vec<Lane> = selected.iter().map(|_| Lane::empty()).collect();
    for number in first_block..=last_block {
        let frame = archive.read_frame(number)?;
        work.add_frame(frame.byte_len());
        for (position, &lane_index) in selected.iter().enumerate() {
            let decoded = frame.decode_lane(lane_index)?;
            work.add_lane(decoded.bits_used, decoded.runs_used, frame.span().len());
            stitched[position].extend(decoded.lane.runs().iter().copied())?;
        }
    }

    let mut pulses = Vec::new();
    for (lane_index, lane) in stitched.iter().enumerate() {
        pulses.extend(analyze_lane(
            lane.runs(),
            lane_index,
            window,
            horizon,
            capture_end,
            query.minimum,
        )?);
    }
    pulses.sort_unstable_by_key(|pulse| (pulse.rise, pulse.lane));
    if pulses.len() > MAX_PULSES {
        return Err(Error::limit("pulse result exceeds output budget"));
    }
    let limit_reached = pulses.iter().any(|pulse| pulse.status == PulseStatus::BudgetLimit);

    Ok(PulseReport {
        window,
        verified,
        outside_limit: query.outside,
        capture_end,
        limit_reached,
        names,
        pulses,
        work,
    })
}

/// Single-lane convenience wrapper mirroring the `episodes` argument shape.
pub fn pulses_for_lane<R: Read + Seek>(
    archive: &mut Archive<R>,
    window: Span,
    lane: &str,
    minimum: u64,
    outside: Option<u64>,
) -> Result<PulseReport> {
    pulses(
        archive,
        window,
        &LaneSelection::Names(vec![lane.to_owned()]),
        PulseQuery::new(minimum, outside)?,
    )
}

/// Compatibility alias for callers that name the operation "find pulses".
pub fn find_pulses<R: Read + Seek>(
    archive: &mut Archive<R>,
    window: Span,
    selection: &LaneSelection,
    query: PulseQuery,
) -> Result<PulseReport> {
    pulses(archive, window, selection, query)
}

/// Compatibility alias for callers that name the operation "recover pulses".
pub fn recover_pulses<R: Read + Seek>(
    archive: &mut Archive<R>,
    window: Span,
    selection: &LaneSelection,
    query: PulseQuery,
) -> Result<PulseReport> {
    pulses(archive, window, selection, query)
}
