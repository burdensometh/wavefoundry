use super::{Change, ChangeSweep, LaneSelection, WindowSweep};
use crate::channel::{Span, State};
use crate::index::{Archive, ReadWork};
use crate::{Error, Result};
use std::collections::VecDeque;
use std::io::{Read, Seek};

const MAX_EXCHANGES: usize = 1_000_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome {
    Received { tick: u64 },
    Masked { tick: u64 },
    TimedOut,
    WindowEnded,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Exchange {
    pub request: u64,
    pub deadline: u64,
    pub outcome: Outcome,
}

#[derive(Debug)]
pub struct LatencyReport {
    pub exchanges: Vec<Exchange>,
    pub unsolicited: u64,
    pub work: ReadWork,
}

#[derive(Clone, Copy, Debug)]
struct Pending {
    tick: u64,
    deadline: u64,
}

struct Machine {
    pending: VecDeque<Pending>,
    output: Vec<Exchange>,
    unsolicited: u64,
    requests: usize,
    limit: u64,
    masked: bool,
}

impl Machine {
    fn new(limit: u64) -> Self {
        Self {
            pending: VecDeque::new(),
            output: Vec::new(),
            unsolicited: 0,
            requests: 0,
            limit,
            masked: false,
        }
    }

    fn complete(&mut self, pending: Pending, outcome: Outcome) {
        self.output.push(Exchange { request: pending.tick, deadline: pending.deadline, outcome });
    }

    fn expire_before(&mut self, tick: u64) {
        while let Some(head) = self.pending.front() {
            if head.deadline >= tick {
                break;
            }
            let timed_out = self.pending.pop_front().expect("front exists");
            self.complete(timed_out, Outcome::TimedOut);
        }
    }

    fn add(&mut self, tick: u64) -> Result<()> {
        if self.requests == MAX_EXCHANGES {
            return Err(Error::limit("request/response report exceeds exchange limit"));
        }
        self.requests += 1;
        let deadline = tick
            .checked_add(self.limit)
            .ok_or_else(|| Error::limit("response deadline overflows the capture clock"))?;
        let pending = Pending { tick, deadline };
        if self.masked {
            self.complete(pending, Outcome::Masked { tick });
        } else {
            self.pending.push_back(pending);
        }
        Ok(())
    }

    fn set_masked(&mut self, masked: bool, tick: u64) {
        if masked {
            while let Some(head) = self.pending.pop_front() {
                self.complete(head, Outcome::Masked { tick });
            }
        }
        self.masked = masked;
    }

    fn response(&mut self, tick: u64) {
        if let Some(first) = self.pending.pop_front() {
            self.complete(first, Outcome::Received { tick });
        } else {
            self.unsolicited += 1;
        }
    }

    fn finish(mut self, until: u64, work: ReadWork) -> LatencyReport {
        self.expire_before(until);
        while let Some(head) = self.pending.pop_front() {
            self.complete(head, Outcome::WindowEnded);
        }
        self.output.sort_unstable_by_key(|item| item.request);
        LatencyReport { exchanges: self.output, unsolicited: self.unsolicited, work }
    }
}

fn is_rise(change: Change) -> bool {
    change.from == State::Low && change.to == State::High
}

#[derive(Default)]
struct TickEvents {
    tick: u64,
    request: bool,
    response: bool,
    mask: Option<bool>,
}

impl TickEvents {
    fn is_at(&self, tick: u64) -> bool {
        self.tick == tick
    }

    fn push(&mut self, change: Change) {
        self.tick = change.tick;
        match change.lane {
            0 => self.request = is_rise(change),
            1 => {
                self.mask = Some(change.to == State::Masked);
                self.response = is_rise(change);
            }
            _ => unreachable!("request/response has exactly two lanes"),
        }
    }

    fn apply(self, machine: &mut Machine) -> Result<()> {
        machine.expire_before(self.tick);
        if let Some(masked) = self.mask {
            machine.set_masked(masked, self.tick);
        }
        if self.request {
            machine.add(self.tick)?;
        }
        if self.response {
            machine.response(self.tick);
        }
        Ok(())
    }
}

pub fn latency<R: Read + Seek>(
    archive: &mut Archive<R>,
    span: Span,
    request: &str,
    response: &str,
    limit: u64,
) -> Result<LatencyReport> {
    let selected = LaneSelection::Names(vec![request.to_owned(), response.to_owned()]);
    let start = super::fetch(archive, Span::from_length(span.start(), 1)?, &selected)?;
    let initial_reply = start.capture.lanes()[1].runs()[0].state;
    let mut machine = Machine::new(limit);
    machine.masked = initial_reply == State::Masked;
    let mut changes = ChangeSweep::new(WindowSweep::open(archive, span, &selected)?);
    let mut pending = TickEvents::default();

    for event in changes.by_ref() {
        let event = event?;
        if !pending.is_at(event.tick) {
            std::mem::take(&mut pending).apply(&mut machine)?;
        }
        pending.push(event);
    }
    pending.apply(&mut machine)?;
    let mut work = start.work;
    work.combine(changes.work());
    Ok(machine.finish(span.end(), work))
}
