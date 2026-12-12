use super::{LaneSelection, WindowSweep};
use crate::channel::{Span, State};
use crate::index::{Archive, ReadWork};
use crate::{Error, Result};
use std::io::{Read, Seek};

const MAX_REGIONS: usize = 1_000_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Stability {
    Settling,
    StableLow,
    StableHigh,
    Unobserved,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Region {
    pub span: Span,
    pub state: Stability,
}

#[derive(Debug)]
pub struct StabilityReport {
    pub lane: String,
    pub settle_ticks: u64,
    pub regions: Vec<Region>,
    pub work: ReadWork,
}

struct Classification {
    source: Option<(u64, State)>,
    regions: Vec<Region>,
    settle: u64,
}

impl Classification {
    fn new(settle: u64) -> Self {
        Self { source: None, regions: Vec::new(), settle }
    }

    fn region(&mut self, start: u64, end: u64, state: Stability) -> Result<()> {
        if start == end {
            return Ok(());
        }
        if let Some(previous) = self.regions.last_mut() {
            if previous.span.end() == start && previous.state == state {
                previous.span = Span::new(previous.span.start(), end)?;
                return Ok(());
            }
        }
        if self.regions.len() == MAX_REGIONS {
            return Err(Error::limit("stability report exceeds region budget"));
        }
        self.regions.push(Region { span: Span::new(start, end)?, state });
        Ok(())
    }

    fn resolve(&mut self, start: u64, end: u64, state: State) -> Result<()> {
        let stable = match state {
            State::Low => Stability::StableLow,
            State::High => Stability::StableHigh,
            State::Masked => return self.region(start, end, Stability::Unobserved),
        };
        let transition = start.saturating_add(self.settle).min(end);
        self.region(start, transition, Stability::Settling)?;
        self.region(transition, end, stable)
    }

    fn observe(&mut self, start: u64, state: State) -> Result<()> {
        match self.source {
            Some((_, current)) if current == state => return Ok(()),
            Some((begin, current)) => self.resolve(begin, start, current)?,
            None => (),
        }
        self.source = Some((start, state));
        Ok(())
    }

    fn finish(mut self, end: u64) -> Result<Vec<Region>> {
        if let Some((start, state)) = self.source.take() {
            self.resolve(start, end, state)?;
        }
        Ok(self.regions)
    }
}

pub fn stability<R: Read + Seek>(
    archive: &mut Archive<R>,
    span: Span,
    lane: &str,
    settle_ticks: u64,
) -> Result<StabilityReport> {
    let select = LaneSelection::Names(vec![lane.to_owned()]);
    let mut sweep = WindowSweep::open(archive, span, &select)?;
    let mut classify = Classification::new(settle_ticks);
    for block in sweep.by_ref() {
        for run in block?.lanes[0].runs() {
            classify.observe(run.span.start(), run.state)?;
        }
    }
    let regions = classify.finish(span.end())?;
    Ok(StabilityReport { lane: lane.to_owned(), settle_ticks, regions, work: sweep.work() })
}
