use super::gaps;
use crate::channel::Span;
use crate::index::{Archive, ReadWork};
use crate::window::LaneSelection;
use crate::Result;
use std::io::{Read, Seek};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LaneLoss {
    pub lane: String,
    pub masked_ticks: u64,
    pub count: u64,
    pub longest: Option<Span>,
    pub leading: bool,
    pub trailing: bool,
}

#[derive(Debug)]
pub struct LossReport {
    pub span: Span,
    pub lanes: Vec<LaneLoss>,
    pub concurrent_ticks: u64,
    pub maximum_concurrent_lanes: u32,
    pub work: ReadWork,
}

pub fn loss<R: Read + Seek>(
    archive: &mut Archive<R>,
    span: Span,
    selection: &LaneSelection,
) -> Result<LossReport> {
    let values = gaps(archive, span, selection, 1)?;
    let mut events = Vec::with_capacity(2 * values.gaps.len());
    let mut lanes = values
        .names
        .into_iter()
        .map(|lane| LaneLoss {
            lane, masked_ticks: 0, count: 0, longest: None, leading: false, trailing: false,
        })
        .collect::<Vec<_>>();

    for interval in values.gaps {
        let lane = &mut lanes[interval.lane];
        let span_length = interval.span.len();
        lane.masked_ticks += span_length;
        lane.count += 1;
        lane.leading |= interval.span.start() == span.start();
        lane.trailing |= interval.span.end() == span.end();
        if lane.longest.map_or(true, |longest| longest.len() < span_length) {
            lane.longest = Some(interval.span);
        }

        events.push((interval.span.start(), 1i32));
        events.push((interval.span.end(), -1i32));
    }

    events.sort_unstable_by_key(|&(tick, _)| tick);
    let (concurrent_ticks, maximum_concurrent_lanes) = aggregate(events, span.start());
    Ok(LossReport {
        span, lanes, concurrent_ticks, maximum_concurrent_lanes, work: values.work,
    })
}

fn aggregate(events: Vec<(u64, i32)>, start: u64) -> (u64, u32) {
    let mut active = 0i32;
    let mut maximum = 0u32;
    let mut concurrent = 0;
    let mut prior = start;
    let mut events = events.into_iter().peekable();

    while let Some((tick, mut delta)) = events.next() {
        if active > 1 {
            concurrent += tick - prior;
        }
        while events.peek().is_some_and(|&(time, _)| time == tick) {
            delta += events.next().expect("peeked event").1;
        }
        active += delta;
        maximum = maximum.max(active as u32);
        prior = tick;
    }

    (concurrent, maximum)
}
