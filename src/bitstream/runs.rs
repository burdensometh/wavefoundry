use super::{BitReader, BitWriter, PackedBits};
use crate::channel::{Lane, Run, Span, State};
use crate::{Error, Result};

#[derive(Debug)]
pub struct LaneEncoding {
    pub bits: PackedBits,
    pub run_count: u32,
}

fn alternate(previous: State, code: bool) -> State {
    match (previous, code) {
        (State::Low, false) => State::High,
        (State::High | State::Masked, false) => State::Low,
        (State::Low | State::High, true) => State::Masked,
        (State::Masked, true) => State::High,
    }
}

pub fn encode(lane: &Lane, span: Span) -> Result<LaneEncoding> {
    if !lane.covers(span) {
        return Err(Error::invalid("lane must cover its encoded block"));
    }

    let run_count = u32::try_from(lane.runs().len())
        .map_err(|_| Error::limit("lane run count does not fit WFV1"))?;
    let mut bits = BitWriter::new();
    let mut previous = None;
    for run in lane.runs() {
        if let Some(state) = previous {
            bits.put(run.state == alternate(state, true))?;
        } else {
            bits.word(u64::from(run.state.code()), 2)?;
        }
        bits.positive(run.span.len())?;
        previous = Some(run.state);
    }

    Ok(LaneEncoding { bits: bits.finish(), run_count })
}

#[derive(Debug)]
pub struct DecodedLane {
    pub lane: Lane,
    pub bits_used: u32,
    pub runs_used: u32,
}

pub struct RunCursor<'a> {
    bits: BitReader<'a>,
    span: Span,
    length: u32,
    count: u32,
    next: u64,
    previous: Option<State>,
}

impl<'a> RunCursor<'a> {
    pub fn new(bytes: &'a [u8], bit_len: u32, run_count: u32, span: Span) -> Result<Self> {
        if run_count == 0 || u64::from(run_count) > span.len() {
            return Err(Error::format("lane run count cannot cover its block"));
        }
        if u64::from(bit_len) < u64::from(run_count) * 2 + 1 {
            return Err(Error::format("too few bits for declared run count"));
        }
        Ok(Self {
            bits: BitReader::new(bytes, bit_len)?,
            span,
            length: run_count,
            count: 0,
            next: span.start(),
            previous: None,
        })
    }

    pub fn next_run(&mut self) -> Result<Option<Run>> {
        if self.count == self.length {
            return Ok(None);
        }

        let state = match self.previous {
            Some(previous) => alternate(previous, self.bits.get()?),
            None => State::from_code(self.bits.word(2)? as u8)?,
        };
        let length = self.bits.positive()?;
        let span = Span::from_length(self.next, length)
            .map_err(|_| Error::format("lane run end overflows tick range"))?;
        if !self.span.encloses(span) {
            return Err(Error::format(format!("lane run crosses block end at {}", self.span.end())));
        }
        self.next = span.end();
        self.count += 1;
        self.previous = Some(state);
        Ok(Some(Run::new(span, state)))
    }

    pub fn progress(&self) -> (u32, u32) {
        (self.bits.consumed(), self.count)
    }

    pub fn finish(self) -> Result<()> {
        if self.count != self.length || self.next != self.span.end() {
            return Err(Error::format("lane ends before its declared block end"));
        }
        self.bits.finish()
    }
}

pub fn decode(bytes: &[u8], bit_len: u32, run_count: u32, span: Span) -> Result<DecodedLane> {
    let mut cursor = RunCursor::new(bytes, bit_len, run_count, span)?;
    let mut lane = Lane::empty();
    while let Some(run) = cursor.next_run()? {
        lane.push(run)?;
    }
    let (bits_used, runs_used) = cursor.progress();
    cursor.finish()?;
    Ok(DecodedLane { lane, bits_used, runs_used })
}
