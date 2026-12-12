use super::{LaneSelection, WindowSweep};
use crate::channel::{Capture, Lane, Run, Schema, Span, State};
use crate::index::{Archive, ReadWork};
use crate::{Error, Result};
use std::io::{Read, Seek};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CombineMode {
    AllHigh,
    AnyHigh,
    OddHigh,
}

impl CombineMode {
    fn evaluate(self, states: &[State]) -> State {
        match self {
            Self::AllHigh => {
                if states.contains(&State::Low) {
                    State::Low
                } else if states.contains(&State::Masked) {
                    State::Masked
                } else {
                    State::High
                }
            }
            Self::AnyHigh => {
                if states.contains(&State::High) {
                    State::High
                } else if states.contains(&State::Masked) {
                    State::Masked
                } else {
                    State::Low
                }
            }
            Self::OddHigh => {
                if states.contains(&State::Masked) {
                    return State::Masked;
                }
                let high = states.iter().filter(|&&state| state == State::High).count();
                if high % 2 == 0 { State::Low } else { State::High }
            }
        }
    }
}

#[derive(Debug)]
pub struct GateReport {
    pub capture: Capture,
    pub work: ReadWork,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GateOptions<'a> {
    pub mode: CombineMode,
    pub dwell: u64,
    pub lane: &'a str,
}

struct DwellFilter {
    hold: u64,
    high: Option<Span>,
    output: Lane,
}

impl DwellFilter {
    fn new(hold: u64) -> Self {
        Self { hold, high: None, output: Lane::empty() }
    }

    fn finalize_high(&mut self) -> Result<()> {
        if let Some(span) = self.high.take() {
            let state = if span.len() < self.hold { State::Low } else { State::High };
            self.output.push(Run::new(span, state))?;
        }
        Ok(())
    }

    fn accept(&mut self, run: Run) -> Result<()> {
        if run.state == State::High {
            let span = match self.high {
                Some(prior) => Span::new(prior.start(), run.span.end())?,
                None => run.span,
            };
            self.high = Some(span);
        } else {
            self.finalize_high()?;
            self.output.push(run)?;
        }
        Ok(())
    }

    fn finish(mut self) -> Result<Lane> {
        self.finalize_high()?;
        Ok(self.output)
    }
}

struct Evaluate<'a> {
    lanes: &'a [Lane],
    offsets: Vec<usize>,
    state: Vec<State>,
    tick: u64,
    end: u64,
    mode: CombineMode,
}

impl<'a> Evaluate<'a> {
    fn open(lanes: &'a [Lane], span: Span, mode: CombineMode) -> Self {
        let state = lanes.iter().map(|lane| lane.runs()[0].state).collect();
        Self { lanes, offsets: vec![0; lanes.len()], state, tick: span.start(), end: span.end(), mode }
    }

    fn ready(&self) -> bool {
        self.tick < self.end
    }

    fn next_run(&mut self) -> Result<Run> {
        let mut end = self.end;
        for (number, input) in self.lanes.iter().enumerate() {
            let mut index = self.offsets[number];
            if input.runs()[index].span.end() == self.tick {
                index += 1;
            }
            let run = input.runs()[index];
            end = end.min(run.span.end());
            self.offsets[number] = index;
            self.state[number] = run.state;
        }
        let span = Span::new(self.tick, end)?;
        self.tick = end;
        Ok(Run::new(span, self.mode.evaluate(&self.state)))
    }
}

pub fn gate<R: Read + Seek>(
    archive: &mut Archive<R>,
    span: Span,
    selection: &LaneSelection,
    options: GateOptions<'_>,
) -> Result<GateReport> {
    if options.dwell == 0 {
        return Err(Error::invalid("the minimum asserted duration must be positive"));
    }
    let schema = archive.header().schema();
    let result_schema = Schema::new(
        schema.identity().to_owned(),
        schema.clock(),
        vec![options.lane.to_owned()],
    )?;
    let mut input = WindowSweep::open(archive, span, selection)?;
    let mut filter = DwellFilter::new(options.dwell);
    for piece in input.by_ref() {
        let piece = piece?;
        let mut evaluator = Evaluate::open(&piece.lanes, piece.span, options.mode);
        while evaluator.ready() {
            filter.accept(evaluator.next_run()?)?;
        }
    }

    let result = Capture::new(result_schema, span, vec![filter.finish()?])?;
    Ok(GateReport { capture: result, work: input.work() })
}
