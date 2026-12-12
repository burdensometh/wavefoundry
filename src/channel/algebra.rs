use super::{Capture, Clock, Lane, Run, Span, State, MAX_TEXT_RUNS, MAX_TICK};
use crate::{Error, Result};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Coverage {
    pub low: u64,
    pub high: u64,
    pub masked: u64,
    pub runs: u64,
}

impl Coverage {
    pub fn add(&mut self, run: Run) {
        let length = run.span.len();
        match run.state {
            State::Low => self.low += length,
            State::High => self.high += length,
            State::Masked => self.masked += length,
        }
        self.runs += 1;
    }
}

pub fn coverage(lane: &Lane) -> Coverage {
    let mut result = Coverage::default();
    for run in lane.runs() {
        result.add(*run);
    }
    result
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Transition {
    pub tick: u64,
    pub previous: State,
    pub next: State,
}

pub fn transitions(lane: &Lane) -> impl Iterator<Item = Transition> + '_ {
    lane.runs().windows(2).map(|pair| Transition {
        tick: pair[1].span.start(),
        previous: pair[0].state,
        next: pair[1].state,
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Intersection {
    pub span: Span,
    pub left: State,
    pub right: State,
}

pub struct IntersectionIter<'a> {
    left: &'a [Run],
    right: &'a [Run],
    left_index: usize,
    right_index: usize,
}

impl Iterator for IntersectionIter<'_> {
    type Item = Intersection;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let left = self.left.get(self.left_index)?;
            let right = self.right.get(self.right_index)?;

            if left.span.end() <= right.span.end() {
                self.left_index += 1;
            }
            if right.span.end() <= left.span.end() {
                self.right_index += 1;
            }
            if let Some(span) = left.span.intersection(right.span) {
                return Some(Intersection { span, left: left.state, right: right.state });
            }
        }
    }
}

pub fn run_intersections<'a>(left: &'a Lane, right: &'a Lane) -> IntersectionIter<'a> {
    IntersectionIter {
        left: left.runs(),
        right: right.runs(),
        left_index: 0,
        right_index: 0,
    }
}

fn convert_tick(tick: u64, from: Clock, to: Clock) -> Result<u64> {
    let product = u128::from(tick) * u128::from(to.hz());
    let divisor = u128::from(from.hz());
    if product % divisor != 0 {
        return Err(Error::conflict(format!(
            "tick {tick} cannot be expressed exactly at {} Hz",
            to.hz()
        )));
    }
    let projected = u64::try_from(product / divisor)
        .map_err(|_| Error::limit("projected time overflow"))?;
    if projected > MAX_TICK {
        return Err(Error::limit("projected time exceeds the capture range"));
    }
    Ok(projected)
}

pub fn projection(capture: &Capture, clock: Clock) -> Result<Capture> {
    let old = capture.schema().clock();
    let project = |span: Span| {
        Span::new(
            convert_tick(span.start(), old, clock)?,
            convert_tick(span.end(), old, clock)?,
        )
    };
    let lanes = capture
        .lanes()
        .iter()
        .map(|lane| {
            let runs = lane
                .runs()
                .iter()
                .map(|run| Ok(Run::new(project(run.span)?, run.state)))
                .collect::<Result<Vec<_>>>()?;
            Lane::new(runs)
        })
        .collect::<Result<Vec<_>>>()?;
    Capture::new(capture.schema().with_clock(clock), project(capture.span())?, lanes)
}

pub fn repeat(capture: &Capture, times: u32) -> Result<Capture> {
    if times == 0 {
        return Err(Error::invalid("repeat count must be positive"));
    }
    let total = capture
        .span()
        .len()
        .checked_mul(u64::from(times))
        .ok_or_else(|| Error::limit("repeated capture length overflow"))?;
    let span = Span::from_length(capture.span().start(), total)?;

    let work: usize = capture
        .lanes()
        .iter()
        .filter(|lane| lane.runs().len() > 1)
        .map(|lane| lane.runs().len())
        .sum();
    if work.saturating_mul(times as usize) > MAX_TEXT_RUNS {
        return Err(Error::limit("repeated capture would exceed logical run limit"));
    }

    let mut lanes = Vec::with_capacity(capture.lanes().len());
    for lane in capture.lanes() {
        let seed = lane.runs();
        if seed.len() == 1 {
            lanes.push(Lane::single(span, seed[0].state));
            continue;
        }

        let mut result = Lane::empty();
        for turn in 0..times {
            let shift = (capture.span().len() * u64::from(turn)) as i64;
            result.extend(lane.shifted(shift)?.runs().iter().copied())?;
        }
        lanes.push(result);
    }

    Capture::new(capture.schema().clone(), span, lanes)
}
