use super::text::Input;
use super::{Capture, Clock, Lane, Run, Schema, Span, State, MAX_LANES, MAX_TEXT_RUNS};
use crate::{Error, Result};
use std::collections::HashSet;
use std::io::BufRead;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Event {
    pub lane: usize,
    pub state: State,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EventBatch {
    pub tick: u64,
    pub events: Vec<Event>,
}

#[derive(Clone)]
struct Track {
    start: u64,
    state: State,
    lane: Lane,
}

pub struct EventRecorder {
    schema: Schema,
    span: Span,
    tracks: Vec<Track>,
    watermark: Option<u64>,
    total_transitions: usize,
}

impl EventRecorder {
    pub fn new(schema: Schema, span: Span, initial: Vec<State>) -> Result<Self> {
        if schema.names().len() != initial.len() {
            return Err(Error::invalid("event capture requires one initial state per lane"));
        }

        let tracks = initial
            .into_iter()
            .map(|state| Track { start: span.start(), state, lane: Lane::empty() })
            .collect();
        Ok(Self { schema, span, tracks, watermark: None, total_transitions: 0 })
    }

    pub fn apply(&mut self, batch: EventBatch) -> Result<()> {
        let tick = batch.tick;
        if !self.span.contains(tick) || self.watermark.is_some_and(|mark| tick <= mark) {
            return Err(Error::invalid(format!("event batch is out of order or outside capture: {tick}")));
        }

        let mut seen = HashSet::with_capacity(batch.events.len());
        let mut changed = 0;
        for change in &batch.events {
            let track = self
                .tracks
                .get(change.lane)
                .ok_or_else(|| Error::invalid("acquisition event names an unknown lane"))?;
            if !seen.insert(change.lane) {
                return Err(Error::conflict(format!("multiple observations for one lane at tick {tick}")));
            }
            if track.state != change.state && track.start != tick {
                changed += 1;
            }
        }

        if self.total_transitions + changed > MAX_TEXT_RUNS - self.tracks.len() {
            return Err(Error::limit("event stream has too many transitions"));
        }
        for change in batch.events {
            let track = &mut self.tracks[change.lane];
            if change.state != track.state {
                if track.start != tick {
                    let span = Span::new(track.start, tick)?;
                    track.lane.push(Run::new(span, track.state))?;
                }
                track.state = change.state;
                track.start = tick;
            }
        }

        self.total_transitions += changed;
        self.watermark = Some(tick);
        Ok(())
    }

    pub fn finish(self) -> Result<Capture> {
        let Self { schema, span, tracks, .. } = self;
        let mut lanes = Vec::with_capacity(tracks.len());
        for mut track in tracks {
            let remaining = Span::new(track.start, span.end())?;
            track.lane.push(Run::new(remaining, track.state))?;
            lanes.push(track.lane);
        }
        Capture::new(schema, span, lanes)
    }
}

fn unsigned(value: Option<&str>, label: &str) -> Result<u64> {
    value
        .ok_or_else(|| Error::invalid(format!("missing event {label}")))?
        .parse()
        .map_err(|_| Error::invalid(format!("invalid event {label}")))
}

fn field<'a>(value: Option<&'a str>, name: &str) -> Result<&'a str> {
    value.ok_or_else(|| Error::invalid(format!("missing event {name}")))
}

fn no_extra<'a>(mut fields: impl Iterator<Item = &'a str>) -> Result<()> {
    if fields.next().is_some() {
        return Err(Error::invalid("extra field in event input"));
    }
    Ok(())
}

struct EventHeader {
    identity: String,
    clock: Clock,
    span: Span,
}

fn read_header(input: &mut Input<impl BufRead>) -> Result<EventHeader> {
    let start_line = input.next()?.ok_or_else(|| Error::invalid("event input is empty"))?;
    let mut fields = start_line.split_whitespace();
    if fields.next() != Some("WFEVT1") {
        return Err(Error::invalid("expected an event header with the WFEVT1 marker"));
    }
    let identity = field(fields.next(), "capture identity")?.to_owned();
    let clock = Clock::new(unsigned(fields.next(), "clock")?)?;
    let start = unsigned(fields.next(), "start")?;
    let until = unsigned(fields.next(), "end")?;
    no_extra(fields)?;
    Ok(EventHeader { identity, clock, span: Span::new(start, until)? })
}

pub struct EventInput<R> {
    input: Input<R>,
    recorder: EventRecorder,
    pending: Option<String>,
}

impl<R: BufRead> EventInput<R> {
    pub fn open(reader: R) -> Result<Self> {
        let mut input = Input::new(reader);
        let EventHeader { identity, clock, span } = read_header(&mut input)?;
        let mut names = Vec::new();
        let mut initial = Vec::new();

        let pending = loop {
            let Some(line) = input.next()? else { break None };
            let mut fields = line.split_whitespace();
            if fields.next() != Some("lane") {
                break Some(line.to_owned());
            }
            if names.len() == MAX_LANES {
                return Err(Error::limit("too many event lanes"));
            }
            let name = field(fields.next(), "lane name")?;
            let state = field(fields.next(), "initial lane state")?.parse()?;
            no_extra(fields)?;
            names.push(name.to_owned());
            initial.push(state);
        };

        let schema = Schema::new(identity, clock, names)?;
        let recorder = EventRecorder::new(schema, span, initial)?;
        Ok(Self { input, recorder, pending })
    }

    fn parse_event(&self, line: &str) -> Result<(u64, Event)> {
        let mut fields = line.split_whitespace();
        if fields.next() != Some("at") {
            return Err(Error::invalid("expected event with 'at TICK LANE STATE'"));
        }
        let tick = unsigned(fields.next(), "tick")?;
        let name = field(fields.next(), "lane name")?;
        let lane = self.recorder.schema.lane(name)?;
        let state = field(fields.next(), "state")?.parse()?;
        no_extra(fields)?;
        Ok((tick, Event { lane, state }))
    }

    pub fn read_capture(mut self) -> Result<Capture> {
        let mut pending_batch: Option<EventBatch> = None;
        let mut rows = 0;
        loop {
            let owned = match self.pending.take() {
                Some(value) => value,
                None => match self.input.next()? {
                    Some(line) => line.to_owned(),
                    None => break,
                },
            };
            rows += 1;
            if rows > MAX_TEXT_RUNS {
                return Err(Error::limit("event stream has too many observations"));
            }

            let (tick, event) = self.parse_event(&owned)?;
            if let Some(batch) = pending_batch.as_mut() {
                if batch.tick == tick {
                    if batch.events.len() == self.recorder.tracks.len() {
                        return Err(Error::conflict(format!("too many observations at tick {tick}")));
                    }
                    batch.events.push(event);
                    continue;
                }
            }
            let next = EventBatch { tick, events: vec![event] };
            if let Some(prior) = pending_batch.replace(next) {
                self.recorder.apply(prior)?;
            }
        }
        if let Some(last) = pending_batch {
            self.recorder.apply(last)?;
        }
        self.recorder.finish()
    }
}
