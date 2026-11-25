use super::{weave, LaneSelection, WindowSweep};
use crate::channel::{Capture, Span, State};
use crate::index::{Archive, ReadWork};
use crate::{Error, Result};
use std::io::{Read, Seek};

const MAX_INTERVALS: usize = 1_000_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Coincidence {
    Confirmed,
    Rejected,
    Unresolved,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ConsensusInterval {
    pub span: Span,
    pub state: Coincidence,
    pub known_high: u16,
    pub masked: u16,
}

impl ConsensusInterval {
    fn from_levels(span: Span, levels: &[State], threshold: u16) -> Self {
        let mut known_high = 0;
        let mut masked = 0;
        for level in levels {
            match level {
                State::High => known_high += 1,
                State::Masked => masked += 1,
                State::Low => (),
            }
        }
        let state = if known_high >= threshold {
            Coincidence::Confirmed
        } else if known_high + masked >= threshold {
            Coincidence::Unresolved
        } else {
            Coincidence::Rejected
        };
        Self { span, state, known_high, masked }
    }

    fn same_evidence(self, another: Self) -> bool {
        self.state == another.state
            && self.known_high == another.known_high
            && self.masked == another.masked
    }
}

#[derive(Debug)]
pub struct CoincidenceReport {
    pub threshold: u16,
    pub names: Vec<String>,
    pub confirmed_ticks: u64,
    pub unresolved_ticks: u64,
    pub rejected_ticks: u64,
    pub ranges: Vec<ConsensusInterval>,
    pub work: ReadWork,
}

impl CoincidenceReport {
    fn push(&mut self, next: ConsensusInterval) -> Result<()> {
        let ticks = next.span.len();
        match next.state {
            Coincidence::Confirmed => self.confirmed_ticks += ticks,
            Coincidence::Rejected => self.rejected_ticks += ticks,
            Coincidence::Unresolved => self.unresolved_ticks += ticks,
        }
        if let Some(previous) = self.ranges.last_mut() {
            if previous.span.end() == next.span.start() && previous.same_evidence(next) {
                previous.span = Span::new(previous.span.start(), next.span.end())?;
                return Ok(());
            }
        }
        if self.ranges.len() == MAX_INTERVALS {
            return Err(Error::limit("coincidence result exceeds interval budget"));
        }
        self.ranges.push(next);
        Ok(())
    }
}

pub fn coincidence<R: Read + Seek>(
    archive: &mut Archive<R>,
    span: Span,
    selection: &LaneSelection,
    threshold: u16,
) -> Result<CoincidenceReport> {
    let schema = archive.header().schema();
    let schema = schema.selected(&selection.choose(schema)?)?;
    if threshold == 0 || usize::from(threshold) > schema.names().len() {
        return Err(Error::invalid("coincidence threshold is outside selected lane count"));
    }
    let mut sweep = WindowSweep::open(archive, span, selection)?;
    let mut result = CoincidenceReport {
        threshold,
        names: sweep.names().to_vec(),
        confirmed_ticks: 0,
        unresolved_ticks: 0,
        rejected_ticks: 0,
        ranges: Vec::new(),
        work: ReadWork::default(),
    };
    for part in sweep.by_ref() {
        let part = part?;
        let partial = Capture::new(schema.clone(), part.span, part.lanes)?;
        for band in weave(&partial)? {
            result.push(ConsensusInterval::from_levels(band.span, &band.states, threshold))?;
        }
    }
    result.work = sweep.work();
    Ok(result)
}
