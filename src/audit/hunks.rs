use crate::channel::{run_intersections, Lane, Run, Span, State};
use crate::index::{Archive, ReadWork};
use crate::window::{LaneSelection, WindowSweep};
use crate::{Error, Result};
use std::io::{Read, Seek};

const MAX_DIFFERENCES: usize = 1_000_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Hunk {
    pub lane: usize,
    pub span: Span,
    pub reference: State,
    pub actual: State,
}

#[derive(Debug)]
pub struct HunkReport {
    pub names: Vec<String>,
    pub hunks: Vec<Hunk>,
    pub reference_work: ReadWork,
    pub actual_work: ReadWork,
}

struct HunkCollector {
    last: Vec<Option<usize>>,
    hunks: Vec<Hunk>,
}

impl HunkCollector {
    fn new(lanes: usize) -> Self {
        Self { last: vec![None; lanes], hunks: Vec::new() }
    }

    fn track(&mut self, lane: usize, left: &Lane, right: &Lane) -> Result<()> {
        for part in run_intersections(left, right) {
            if part.left == part.right {
                self.last[lane] = None;
                continue;
            }

            if let Some(index) = self.last[lane] {
                let prior = &mut self.hunks[index];
                if prior.span.end() == part.span.start()
                    && prior.reference == part.left
                    && prior.actual == part.right
                {
                    prior.span = Span::new(prior.span.start(), part.span.end())?;
                    continue;
                }
            }

            if self.hunks.len() == MAX_DIFFERENCES {
                return Err(Error::limit("difference report exceeds hunk budget"));
            }
            self.last[lane] = Some(self.hunks.len());
            self.hunks.push(Hunk { lane, span: part.span, reference: part.left, actual: part.right });
        }
        Ok(())
    }
}

fn clip_lane(lane: &Lane, span: Span) -> Result<Lane> {
    let runs = lane.runs();
    let first = runs.partition_point(|run| run.span.end() <= span.start());
    let after = runs.partition_point(|run| run.span.start() < span.end());
    let clipped = runs[first..after].iter().filter_map(|row: &Run| row.clipped(span));
    Lane::new(clipped)
}

/// Produces all contiguous mismatches. Each side advances independently as its
/// current frame ends, so a change of physical layout does not split a hunk.
pub fn hunks<L, R>(
    reference: &mut Archive<L>,
    actual: &mut Archive<R>,
    span: Span,
    selection: &LaneSelection,
) -> Result<HunkReport>
where
    L: Read + Seek,
    R: Read + Seek,
{
    if reference.header().schema().clock() != actual.header().schema().clock() {
        return Err(Error::conflict("difference report requires identical clock rates"));
    }
    let mut left = WindowSweep::open(reference, span, selection)?;
    let names = left.names().to_vec();
    let selection = LaneSelection::Names(names.clone());
    let mut right = WindowSweep::open(actual, span, &selection)?;
    let mut report = HunkCollector::new(names.len());
    let mut l = left.next().transpose()?;
    let mut r = right.next().transpose()?;
    let mut next = span.start();

    while let (Some(a), Some(b)) = (&l, &r) {
        let overlap = a
            .span
            .intersection(b.span)
            .filter(|section| section.start() == next)
            .ok_or_else(|| Error::format("difference inputs have a time gap"))?;
        for (lane, (l, r)) in a.lanes.iter().zip(&b.lanes).enumerate() {
            report.track(lane, &clip_lane(l, overlap)?, &clip_lane(r, overlap)?)?;
        }

        let left_done = a.span.end() == overlap.end();
        let right_done = b.span.end() == overlap.end();
        if left_done {
            l = left.next().transpose()?;
        }
        if right_done {
            r = right.next().transpose()?;
        }
        next = overlap.end();
    }

    if next != span.end() {
        return Err(Error::format("difference inputs did not cover the requested window"));
    }
    report.hunks.sort_unstable_by_key(|hunk| (hunk.span.start(), hunk.lane));
    Ok(HunkReport {
        names,
        hunks: report.hunks,
        reference_work: left.work(),
        actual_work: right.work(),
    })
}
