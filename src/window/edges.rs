use crate::channel::{transitions, Capture, Span, State};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Edge {
    pub tick: u64,
    pub lane: usize,
    pub previous: State,
    pub next: State,
}

pub fn edges(capture: &Capture) -> Vec<Edge> {
    let mut output = Vec::new();
    for (lane, trace) in capture.lanes().iter().enumerate() {
        output.extend(transitions(trace).map(|transition| Edge {
            tick: transition.tick,
            lane,
            previous: transition.previous,
            next: transition.next,
        }));
    }
    output.sort_unstable_by_key(|edge| (edge.tick, edge.lane));
    output
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PulseFragment {
    pub lane: usize,
    pub span: Span,
}

pub fn high_fragments(capture: &Capture, minimum: u64) -> Vec<PulseFragment> {
    let mut output = Vec::new();
    for (lane, trace) in capture.lanes().iter().enumerate() {
        for run in trace.runs() {
            if run.state == State::High && run.span.len() >= minimum {
                output.push(PulseFragment { lane, span: run.span });
            }
        }
    }
    output.sort_unstable_by_key(|pulse| (pulse.span.start(), pulse.lane));
    output
}
