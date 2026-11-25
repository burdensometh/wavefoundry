use crate::channel::{Span, State};
use crate::index::{Archive, ReadWork};
use crate::window::{LaneSelection, WindowSweep};
use crate::{Error, Result};
use std::io::{Read, Seek};

const MAX_ROWS: usize = 1_000_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Gap {
    pub lane: usize,
    pub span: Span,
    pub prior: Option<State>,
    pub after: Option<State>,
}

#[derive(Debug)]
pub struct GapReport {
    pub names: Vec<String>,
    pub gaps: Vec<Gap>,
    pub work: ReadWork,
}

struct LaneTracker {
    previous: Option<State>,
    open: Option<(u64, Option<State>)>,
}

impl LaneTracker {
    fn accept(&mut self, state: State, tick: u64) -> Option<(u64, State, Option<State>)> {
        let mut closed = None;
        if state == State::Masked {
            if self.open.is_none() {
                self.open = Some((tick, self.previous));
            }
        } else if let Some((start, previous)) = self.open.take() {
            closed = Some((start, state, previous));
        }
        self.previous = Some(state);
        closed
    }
}

struct Collect {
    minimum: u64,
    gaps: Vec<Gap>,
}

impl Collect {
    fn push(
        &mut self,
        lane: usize,
        start: u64,
        end: u64,
        prior: Option<State>,
        after: Option<State>,
    ) -> Result<()> {
        if end - start < self.minimum {
            return Ok(());
        }
        if self.gaps.len() == MAX_ROWS {
            return Err(Error::limit("masked interval count exceeds output budget"));
        }
        self.gaps.push(Gap { lane, span: Span::new(start, end)?, prior, after });
        Ok(())
    }
}

pub fn gaps<R: Read + Seek>(
    archive: &mut Archive<R>,
    span: Span,
    selection: &LaneSelection,
    minimum: u64,
) -> Result<GapReport> {
    if minimum == 0 {
        return Err(Error::invalid("minimum masked duration must be positive"));
    }
    let mut sweep = WindowSweep::open(archive, span, selection)?;
    let names = sweep.names().to_vec();
    let mut trackers = (0..names.len())
        .map(|_| LaneTracker { previous: None, open: None })
        .collect::<Vec<_>>();
    let mut result = Collect { minimum, gaps: Vec::new() };
    for piece in sweep.by_ref() {
        let piece = piece?;
        for (index, (trace, tracker)) in piece.lanes.iter().zip(&mut trackers).enumerate() {
            for row in trace.runs() {
                let tick = row.span.start();
                if let Some((start, after, prior)) = tracker.accept(row.state, tick) {
                    result.push(index, start, tick, prior, Some(after))?;
                }
            }
        }
    }
    for (index, tracker) in trackers.into_iter().enumerate() {
        if let Some((tick, prior)) = tracker.open {
            result.push(index, tick, span.end(), prior, None)?;
        }
    }
    result.gaps.sort_unstable_by_key(|gap| (gap.span.start(), gap.lane));
    Ok(GapReport { names, gaps: result.gaps, work: sweep.work() })
}
