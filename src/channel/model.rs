use crate::{Error, Result};
use std::collections::HashSet;
use std::fmt;
use std::str::FromStr;

pub const MAX_TICK: u64 = i64::MAX as u64;
pub const MAX_LANES: usize = 128;
pub const MAX_TEXT_RUNS: usize = 4_000_000;
const MAX_TEXT_LABEL: usize = 96;

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum State {
    Low,
    High,
    Masked,
}

impl State {
    pub fn code(self) -> u8 {
        match self {
            Self::Low => 0,
            Self::High => 1,
            Self::Masked => 2,
        }
    }

    pub fn from_code(code: u8) -> Result<Self> {
        match code {
            0 => Ok(Self::Low),
            1 => Ok(Self::High),
            2 => Ok(Self::Masked),
            _ => Err(Error::format("unknown lane state")),
        }
    }

    pub fn level(self) -> Option<bool> {
        match self {
            Self::Low => Some(false),
            Self::High => Some(true),
            Self::Masked => None,
        }
    }
}

impl fmt::Display for State {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(match self {
            Self::Low => "0",
            Self::High => "1",
            Self::Masked => "x",
        })
    }
}

impl FromStr for State {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self> {
        match value {
            "0" => Ok(Self::Low),
            "1" => Ok(Self::High),
            "x" => Ok(Self::Masked),
            _ => Err(Error::invalid(format!("invalid lane state {value:?}"))),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Span {
    start: u64,
    end: u64,
}

impl Span {
    pub fn new(start: u64, end: u64) -> Result<Self> {
        if start >= end || end > MAX_TICK {
            return Err(Error::invalid(format!("invalid span [{start}, {end})")));
        }
        Ok(Self { start, end })
    }

    pub fn from_length(start: u64, length: u64) -> Result<Self> {
        let end = start
            .checked_add(length)
            .ok_or_else(|| Error::limit("time addition overflow"))?;
        Self::new(start, end)
    }

    pub fn start(self) -> u64 {
        self.start
    }

    pub fn end(self) -> u64 {
        self.end
    }

    pub fn len(self) -> u64 {
        self.end - self.start
    }

    pub fn contains(self, tick: u64) -> bool {
        self.start <= tick && tick < self.end
    }

    pub fn encloses(self, other: Self) -> bool {
        self.start <= other.start && other.end <= self.end
    }

    pub fn intersection(self, other: Self) -> Option<Self> {
        let start = self.start.max(other.start);
        let end = self.end.min(other.end);
        (start < end).then_some(Self { start, end })
    }

    pub fn split_at(self, tick: u64) -> Option<(Self, Self)> {
        if tick <= self.start || tick >= self.end {
            return None;
        }
        Some((
            Self { start: self.start, end: tick },
            Self { start: tick, end: self.end },
        ))
    }

    pub fn shifted(self, delta: i64) -> Result<Self> {
        let start = self
            .start
            .checked_add_signed(delta)
            .ok_or_else(|| Error::invalid("span starts before tick zero or overflows"))?;
        Self::from_length(start, self.len())
    }
}

impl fmt::Display for Span {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}..{}", self.start, self.end)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Clock {
    name_hz: u64,
}

impl Clock {
    pub fn new(hz: u64) -> Result<Self> {
        if hz == 0 || hz > MAX_TICK {
            return Err(Error::invalid("clock rate must be positive and fit in 63 bits"));
        }
        Ok(Self { name_hz: hz })
    }

    pub fn hz(self) -> u64 {
        self.name_hz
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Schema {
    identity: String,
    clock: Clock,
    lanes: Vec<String>,
}

fn validate_label(name: &str) -> Result<()> {
    let len = name.len();
    let all_allowed = name.bytes().all(|byte| {
        byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')
    });
    if len == 0 || len > MAX_TEXT_LABEL || !all_allowed {
        return Err(Error::invalid(format!("invalid capture or lane name {name:?}")));
    }
    Ok(())
}

impl Schema {
    pub fn new(identity: String, clock: Clock, lanes: Vec<String>) -> Result<Self> {
        validate_label(&identity)?;
        if lanes.is_empty() || lanes.len() > MAX_LANES {
            return Err(Error::invalid(format!("lane count must be in 1..={MAX_LANES}")));
        }

        let mut seen = HashSet::with_capacity(lanes.len());
        for lane in &lanes {
            validate_label(lane)?;
            if !seen.insert(lane.as_str()) {
                return Err(Error::invalid(format!("duplicate lane {lane:?}")));
            }
        }
        Ok(Self { identity, clock, lanes })
    }

    pub fn identity(&self) -> &str {
        &self.identity
    }

    pub fn clock(&self) -> Clock {
        self.clock
    }

    pub fn names(&self) -> &[String] {
        &self.lanes
    }

    pub fn lane(&self, name: &str) -> Result<usize> {
        self.lanes
            .iter()
            .position(|candidate| candidate == name)
            .ok_or_else(|| Error::invalid(format!("unknown lane {name:?}")))
    }

    pub fn selected(&self, names: &[usize]) -> Result<Self> {
        let lanes = names
            .iter()
            .map(|&lane| {
                self.lanes
                    .get(lane)
                    .cloned()
                    .ok_or_else(|| Error::invalid("lane index is outside the capture schema"))
            })
            .collect::<Result<Vec<_>>>()?;
        Self::new(self.identity.clone(), self.clock, lanes)
    }

    pub fn with_clock(&self, clock: Clock) -> Self {
        Self {
            identity: self.identity.clone(),
            clock,
            lanes: self.lanes.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Run {
    pub span: Span,
    pub state: State,
}

impl Run {
    pub fn new(span: Span, state: State) -> Self {
        Self { span, state }
    }

    pub fn clipped(self, span: Span) -> Option<Self> {
        self.span.intersection(span).map(|span| Self { span, state: self.state })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Lane {
    runs: Vec<Run>,
}

impl Lane {
    pub fn empty() -> Self {
        Self { runs: Vec::new() }
    }

    pub fn single(span: Span, state: State) -> Self {
        Self { runs: vec![Run::new(span, state)] }
    }

    pub fn new(runs: impl IntoIterator<Item = Run>) -> Result<Self> {
        let mut lane = Self::empty();
        for run in runs {
            lane.push(run)?;
        }
        if lane.runs.is_empty() {
            return Err(Error::invalid("a lane must cover at least one tick"));
        }
        Ok(lane)
    }

    pub fn push(&mut self, run: Run) -> Result<()> {
        if let Some(last) = self.runs.last_mut() {
            if last.span.end != run.span.start {
                return Err(Error::invalid(format!(
                    "lane discontinuity: previous end {}, next start {}",
                    last.span.end, run.span.start
                )));
            }
            if last.state == run.state {
                last.span.end = run.span.end;
                return Ok(());
            }
        }
        self.runs.push(run);
        Ok(())
    }

    pub fn runs(&self) -> &[Run] {
        &self.runs
    }

    pub fn first_tick(&self) -> Option<u64> {
        self.runs.first().map(|run| run.span.start)
    }

    pub fn end_tick(&self) -> Option<u64> {
        self.runs.last().map(|run| run.span.end)
    }

    pub fn covers(&self, span: Span) -> bool {
        self.first_tick() == Some(span.start) && self.end_tick() == Some(span.end)
    }

    pub fn state_at(&self, tick: u64) -> Option<State> {
        let offset = self.runs.partition_point(|run| run.span.end <= tick);
        let run = self.runs.get(offset)?;
        run.span.contains(tick).then_some(run.state)
    }

    pub fn slice(&self, span: Span) -> Result<Self> {
        let first = self.runs.partition_point(|run| run.span.end <= span.start);
        let last = self.runs.partition_point(|run| run.span.start < span.end);
        Self::new(self.runs[first..last].iter().filter_map(|run| run.clipped(span)))
    }

    pub fn shifted(&self, delta: i64) -> Result<Self> {
        let runs = self
            .runs
            .iter()
            .map(|run| Ok(Run::new(run.span.shifted(delta)?, run.state)))
            .collect::<Result<Vec<_>>>()?;
        Self::new(runs)
    }

    pub fn extend(&mut self, runs: impl IntoIterator<Item = Run>) -> Result<()> {
        for run in runs {
            self.push(run)?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Capture {
    schema: Schema,
    span: Span,
    lanes: Vec<Lane>,
}

impl Capture {
    pub fn new(schema: Schema, span: Span, lanes: Vec<Lane>) -> Result<Self> {
        if lanes.len() != schema.lanes.len() {
            return Err(Error::invalid("capture does not have one trace for every lane"));
        }
        for (index, lane) in lanes.iter().enumerate() {
            if !lane.covers(span) {
                return Err(Error::invalid(format!(
                    "lane {} must cover capture span {span}",
                    schema.names()[index]
                )));
            }
        }
        Ok(Self { schema, span, lanes })
    }

    pub fn schema(&self) -> &Schema {
        &self.schema
    }

    pub fn span(&self) -> Span {
        self.span
    }

    pub fn lanes(&self) -> &[Lane] {
        &self.lanes
    }

    pub fn slice(&self, span: Span, selected: &[usize]) -> Result<Self> {
        if !self.span.encloses(span) {
            return Err(Error::invalid(format!("capture does not enclose {span}")));
        }
        let schema = self.schema.selected(selected)?;
        let lanes = selected
            .iter()
            .map(|&lane| self.lanes[lane].slice(span))
            .collect::<Result<Vec<_>>>()?;
        Self::new(schema, span, lanes)
    }
}
