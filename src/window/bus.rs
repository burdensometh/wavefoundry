use super::{Change, ChangeSweep, LaneSelection, WindowSweep};
use crate::channel::{Span, State};
use crate::index::{Archive, ReadWork};
use crate::{Error, Result};
use std::io::{Read, Seek};

const BUS_WIDTH: usize = 64;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Strobe {
    Rising,
    Falling,
}

impl Strobe {
    fn accepts(self, change: Change) -> bool {
        match self {
            Self::Rising => change.from == State::Low && change.to == State::High,
            Self::Falling => change.from == State::High && change.to == State::Low,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BusWord {
    pub tick: u64,
    pub value: u64,
    pub known: u64,
}

#[derive(Debug)]
pub struct BusReport {
    pub words: Vec<BusWord>,
    pub work: ReadWork,
}

fn state_mask(states: &[State], tick: u64) -> BusWord {
    let mut known = 0;
    let mut value = 0;
    for (number, state) in states.iter().copied().enumerate() {
        let bit = 1u64 << number;
        if let Some(level) = state.level() {
            known |= bit;
            if level {
                value |= bit;
            }
        }
    }
    BusWord { tick, value, known }
}

fn flush_pending(
    tick: Option<u64>,
    accept: bool,
    states: &[State],
    output: &mut Vec<BusWord>,
) {
    if let Some(tick) = tick.filter(|_| accept) {
        output.push(state_mask(states, tick));
    }
}

pub fn sample_bus<R: Read + Seek>(
    archive: &mut Archive<R>,
    span: Span,
    strobe_lane: &str,
    data_lanes: &[String],
    strobe: Strobe,
) -> Result<BusReport> {
    if data_lanes.is_empty() || data_lanes.len() > BUS_WIDTH {
        return Err(Error::invalid("data bus must have between 1 and 64 lanes"));
    }
    let mut names = data_lanes.to_vec();
    names.push(strobe_lane.to_owned());
    let selection = LaneSelection::Names(names);
    let first_tick = Span::from_length(span.start(), 1)?;
    let leading = super::fetch(archive, first_tick, &selection)?;
    let mut states: Vec<_> = leading
        .capture
        .lanes()
        .iter()
        .take(data_lanes.len())
        .map(|lane| lane.runs()[0].state)
        .collect();
    let sweep = WindowSweep::open(archive, span, &selection)?;
    let mut changes = ChangeSweep::new(sweep);
    let mut previous_tick = None;
    let mut accepted = false;
    let mut words = Vec::new();

    for change in changes.by_ref() {
        let change = change?;
        if previous_tick != Some(change.tick) {
            flush_pending(previous_tick, accepted, &states, &mut words);
            previous_tick = Some(change.tick);
            accepted = false;
        }
        if change.lane == data_lanes.len() {
            accepted |= strobe.accepts(change);
        } else {
            states[change.lane] = change.to;
        }
    }
    flush_pending(previous_tick, accepted, &states, &mut words);
    let mut work = leading.work;
    work.combine(changes.work());
    Ok(BusReport { words, work })
}
