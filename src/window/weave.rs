use crate::channel::{Capture, Span, State};
use crate::{Error, Result};
use std::cmp::Reverse;
use std::collections::BinaryHeap;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Weave {
    pub span: Span,
    pub states: Vec<State>,
}

pub struct WeaveIter<'a> {
    capture: &'a Capture,
    states: Vec<State>,
    pending: BinaryHeap<Reverse<(u64, usize, usize)>>,
    start: u64,
}

impl Iterator for WeaveIter<'_> {
    type Item = Weave;

    fn next(&mut self) -> Option<Self::Item> {
        if self.start == self.capture.span().end() {
            return None;
        }
        let end = self.pending.peek().map_or(self.capture.span().end(), |item| item.0.0);
        let span = Span::new(self.start, end).expect("weave boundaries progress monotonically");
        let states = self.states.clone();

        while let Some(&Reverse((tick, lane, offset))) = self.pending.peek() {
            if tick != end {
                break;
            }
            self.pending.pop();
            let runs = self.capture.lanes()[lane].runs();
            self.states[lane] = runs[offset].state;
            if let Some(next) = runs.get(offset + 1) {
                self.pending.push(Reverse((next.span.start(), lane, offset + 1)));
            }
        }

        self.start = end;
        Some(Weave { span, states })
    }
}

pub fn weave(capture: &Capture) -> Result<WeaveIter<'_>> {
    let mut states = Vec::with_capacity(capture.lanes().len());
    let mut pending = BinaryHeap::with_capacity(capture.lanes().len());

    for (lane, trace) in capture.lanes().iter().enumerate() {
        let first = trace
            .runs()
            .first()
            .ok_or_else(|| Error::invalid("weave requires a leading state for every lane"))?;
        states.push(first.state);
        if let Some(second) = trace.runs().get(1) {
            pending.push(Reverse((second.span.start(), lane, 1)));
        }
    }

    Ok(WeaveIter { capture, states, pending, start: capture.span().start() })
}
