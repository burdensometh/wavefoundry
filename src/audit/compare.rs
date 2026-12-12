use crate::channel::{run_intersections, Span, State};
use crate::index::{Archive, ReadWork};
use crate::window::{fetch, LaneSelection};
use crate::{Error, Result};
use std::io::{Read, Seek};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Difference {
    pub lane: usize,
    pub span: Span,
    pub left: State,
    pub right: State,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LaneComparison {
    pub name: String,
    pub equal: u64,
    pub different: u64,
}

#[derive(Debug)]
pub struct CompareReport {
    pub span: Span,
    pub lanes: Vec<LaneComparison>,
    pub first: Option<Difference>,
    pub left_work: ReadWork,
    pub right_work: ReadWork,
}

pub fn compare<L, R>(
    left: &mut Archive<L>,
    right: &mut Archive<R>,
    span: Span,
    selection: &LaneSelection,
) -> Result<CompareReport>
where
    L: Read + Seek,
    R: Read + Seek,
{
    if left.header().schema().clock() != right.header().schema().clock() {
        return Err(Error::conflict("compare requires the same clock"));
    }

    // Match stable names rather than physical lane numbers.
    let selection = match selection {
        LaneSelection::All => LaneSelection::Names(left.header().schema().names().to_vec()),
        names => names.clone(),
    };
    let left = fetch(left, span, &selection)?;
    let right = fetch(right, span, &selection)?;
    let names = left.capture.schema().names();
    let mut summary = Vec::with_capacity(names.len());
    let mut first: Option<Difference> = None;

    for (lane, ((name, left), right)) in names
        .iter()
        .zip(left.capture.lanes())
        .zip(right.capture.lanes())
        .enumerate()
    {
        let mut current = LaneComparison { name: name.clone(), equal: 0, different: 0 };
        for intersection in run_intersections(left, right) {
            if intersection.left == intersection.right {
                current.equal += intersection.span.len();
                continue;
            }
            current.different += intersection.span.len();
            let tick = intersection.span.start();
            if first.map_or(true, |prior| (tick, lane) < (prior.span.start(), prior.lane)) {
                first = Some(Difference {
                    lane,
                    span: intersection.span,
                    left: intersection.left,
                    right: intersection.right,
                });
            }
        }
        summary.push(current);
    }

    Ok(CompareReport {
        span,
        lanes: summary,
        first,
        left_work: left.work,
        right_work: right.work,
    })
}
