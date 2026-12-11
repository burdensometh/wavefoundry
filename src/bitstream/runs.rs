use super::{BitReader, BitWriter, PackedBits};
use crate::channel::{Lane, Run, Span, State};
use crate::{Error, Result};

/// A lane records a checkpoint every this many stored runs. A checkpoint lets a
/// reader open one lane in the middle of a block: it names the stored run, its
/// bit offset, its first tick and the state of the preceding run. New archives
/// (WFB2 frames) carry the table; the offsets and states are otherwise a pure
/// function of the bitstream, so a decoder can reconstruct them on demand.
pub const CHECKPOINT_INTERVAL: u32 = 64;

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

/// One entry of a lane's checkpoint table. `run` is the zero-based stored run
/// index, `bit_offset` its position in the lane's bit window, `tick` its first
/// tick, and `previous` the state of the run that ends there (which is always
/// `Some` for a stored checkpoint).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Checkpoint {
    pub run: u32,
    pub bit_offset: u32,
    pub tick: u64,
    pub previous: Option<State>,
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

    /// Opens a cursor at a stored checkpoint, starting with stored run `checkpoint.run`.
    pub fn resume(
        bytes: &'a [u8],
        bit_len: u32,
        run_count: u32,
        span: Span,
        checkpoint: Checkpoint,
    ) -> Result<Self> {
        if checkpoint.run >= run_count {
            return Err(Error::format("checkpoint names a run outside its lane"));
        }
        if checkpoint.bit_offset > bit_len {
            return Err(Error::format("checkpoint bit offset is outside its lane window"));
        }
        if checkpoint.run == 0 {
            return Err(Error::format("checkpoint must follow at least one stored run"));
        }
        if !span.contains(checkpoint.tick) {
            return Err(Error::format("checkpoint tick is outside its block"));
        }
        let mut bits = BitReader::new(bytes, bit_len)?;
        bits.skip(checkpoint.bit_offset)?;
        Ok(Self {
            bits,
            span,
            length: run_count,
            count: checkpoint.run,
            next: checkpoint.tick,
            previous: checkpoint.previous,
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

    pub fn position(&self) -> u32 {
        self.bits.position()
    }

    pub fn run_index(&self) -> u32 {
        self.count
    }

    pub fn previous_state(&self) -> Option<State> {
        self.previous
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

/// Walks a lane's stored runs and returns the checkpoints that describe it.
/// Run 0 is implicit (bit 0, block start, absolute state), so it is not stored;
/// the rest appear at every `CHECKPOINT_INTERVAL`th stored run. This is a full
/// scan and is used by `verify` and to build the WFB2 table.
pub fn checkpoints(
    bytes: &[u8],
    bit_len: u32,
    run_count: u32,
    span: Span,
) -> Result<Vec<Checkpoint>> {
    let mut cursor = RunCursor::new(bytes, bit_len, run_count, span)?;
    let mut out = Vec::new();
    let mut previous_tick = span.start();
    let mut previous_state = None;
    loop {
        let run_index = cursor.run_index();
        if run_index == run_count {
            break;
        }
        let position = cursor.position();
        if run_index != 0 && run_index % CHECKPOINT_INTERVAL == 0 {
            out.push(Checkpoint {
                run: run_index,
                bit_offset: position,
                tick: previous_tick,
                previous: previous_state,
            });
        }
        match cursor.next_run()? {
            Some(run) => {
                previous_tick = run.span.end();
                previous_state = Some(run.state);
            }
            None => break,
        }
    }
    cursor.finish()?;
    Ok(out)
}

/// Decodes stored runs `[first, first + count)` of a lane, using the checkpoint
/// at or before `first` so only a bounded suffix of the block is touched. When
/// `count` is `None` it decodes through the final run. A run in progress at the
/// start is never split: the caller aligns `first` to a stored run boundary.
pub fn decode_range(
    bytes: &[u8],
    bit_len: u32,
    run_count: u32,
    span: Span,
    checkpoints: &[Checkpoint],
    first: u32,
    count: Option<u32>,
) -> Result<DecodedLane> {
    if first > run_count {
        return Err(Error::format("run range starts beyond its lane"));
    }
    // Run 0 is always a valid base, even when no checkpoint is stored.
    let base = checkpoints
        .iter()
        .rev()
        .find(|checkpoint| checkpoint.run <= first)
        .copied()
        .unwrap_or(Checkpoint { run: 0, bit_offset: 0, tick: span.start(), previous: None });
    let mut cursor = if base.run == 0 {
        RunCursor::new(bytes, bit_len, run_count, span)?
    } else {
        RunCursor::resume(bytes, bit_len, run_count, span, base)?
    };
    // Runs and bits before the checkpoint are never touched; measure the work
    // actually done so the caller can report a bounded decode.
    let start_bit = cursor.position();
    let start_run = cursor.run_index();

    // Skip the runs between the checkpoint and the requested first run.
    while cursor.run_index() < first {
        if cursor.next_run()?.is_none() {
            return Err(Error::format("lane ends before the requested run"));
        }
    }

    let mut lane = Lane::empty();
    let want = count.unwrap_or(u32::MAX);
    let mut taken = 0u32;
    while taken < want {
        match cursor.next_run()? {
            Some(run) => {
                lane.push(run)?;
                taken += 1;
            }
            None => break,
        }
    }
    let bits_used = cursor.position() - start_bit;
    let runs_used = cursor.run_index() - start_run;
    Ok(DecodedLane { lane, bits_used, runs_used })
}

pub fn decode(bytes: &[u8], bit_len: u32, run_count: u32, span: Span) -> Result<DecodedLane> {    let mut cursor = RunCursor::new(bytes, bit_len, run_count, span)?;
    let mut lane = Lane::empty();
    while let Some(run) = cursor.next_run()? {
        lane.push(run)?;
    }
    let (bits_used, runs_used) = cursor.progress();
    cursor.finish()?;
    Ok(DecodedLane { lane, bits_used, runs_used })
}
