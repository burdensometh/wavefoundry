use super::{LaneSelection, WindowSweep};
use crate::channel::{Run, Span, State};
use crate::index::{Archive, ReadWork};
use crate::{Error, Result};
use std::io::{Read, Seek};

pub const MAX_BUCKETS: usize = 100_000;
const MAX_CELLS: usize = 2_000_000;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Activity {
    pub low: u64,
    pub high: u64,
    pub masked: u64,
    pub rising: u64,
    pub falling: u64,
    pub masked_edges: u64,
}

impl Activity {
    fn mark_run(&mut self, state: State, ticks: u64) {
        match state {
            State::Low => self.low += ticks,
            State::High => self.high += ticks,
            State::Masked => self.masked += ticks,
        }
    }

    fn mark_transition(&mut self, from: State, to: State) {
        match (from, to) {
            (State::Low, State::High) => self.rising += 1,
            (State::High, State::Low) => self.falling += 1,
            (State::Masked, State::Low | State::High)
            | (State::Low | State::High, State::Masked) => self.masked_edges += 1,
            _ => (),
        }
    }
}

#[derive(Debug)]
pub struct ActivityBucket {
    pub span: Span,
    pub lanes: Vec<Activity>,
}

#[derive(Debug)]
pub struct ActivityReport {
    pub names: Vec<String>,
    pub buckets: Vec<ActivityBucket>,
    pub work: ReadWork,
}

struct Buckets {
    start: u64,
    width: u64,
    rows: Vec<ActivityBucket>,
}

impl Buckets {
    fn new(span: Span, width: u64, lanes: usize) -> Result<Self> {
        if width == 0 {
            return Err(Error::invalid("activity bucket width must be positive"));
        }
        let count = usize::try_from(span.len().div_ceil(width))
            .map_err(|_| Error::limit("activity bucket count overflow"))?;
        if count > MAX_BUCKETS || count.saturating_mul(lanes) > MAX_CELLS {
            return Err(Error::limit("activity request exceeds bucket or lane budget"));
        }
        let mut rows = Vec::with_capacity(count);
        for index in 0..count {
            let start = span.start() + (index as u64) * width;
            let size = width.min(span.end() - start);
            rows.push(ActivityBucket { span: Span::from_length(start, size)?, lanes: vec![Activity::default(); lanes] });
        }
        Ok(Self { start: span.start(), width, rows })
    }

    fn add(&mut self, run: Run, lane: usize, previous: Option<State>) {
        let first = ((run.span.start() - self.start) / self.width) as usize;
        let last = ((run.span.end() - 1 - self.start) / self.width) as usize;
        if let Some(from) = previous {
            self.rows[first].lanes[lane].mark_transition(from, run.state);
        }

        for bucket in &mut self.rows[first..=last] {
            let start = bucket.span.start().max(run.span.start());
            let end = bucket.span.end().min(run.span.end());
            bucket.lanes[lane].mark_run(run.state, end - start);
        }
    }
}

pub fn activity<R: Read + Seek>(
    archive: &mut Archive<R>,
    span: Span,
    selection: &LaneSelection,
    bucket_ticks: u64,
) -> Result<ActivityReport> {
    let mut sweep = WindowSweep::open(archive, span, selection)?;
    let names = sweep.names().to_vec();
    let mut accumulator = Buckets::new(span, bucket_ticks, names.len())?;
    let mut previous = vec![None; names.len()];

    for piece in sweep.by_ref() {
        for (number, trace) in piece?.lanes.iter().enumerate() {
            for &run in trace.runs() {
                accumulator.add(run, number, previous[number]);
                previous[number] = Some(run.state);
            }
        }
    }

    Ok(ActivityReport { names, buckets: accumulator.rows, work: sweep.work() })
}
