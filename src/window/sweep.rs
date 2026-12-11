use super::LaneSelection;
use crate::bitstream::Checkpoint;
use crate::channel::{Lane, Span, State};
use crate::encoder::FrameLane;
use crate::index::{Archive, ReadWork};
use crate::{Error, Result};
use std::io::{Read, Seek};
use std::ops::RangeInclusive;

#[derive(Debug)]
pub struct DecodedBlock {
    pub number: u32,
    pub physical_span: Span,
    pub span: Span,
    pub lanes: Vec<Lane>,
}

pub struct WindowSweep<'a, R> {
    archive: &'a mut Archive<R>,
    request: Span,
    names: Vec<String>,
    lanes: Vec<usize>,
    cursor: RangeInclusive<u32>,
    work: ReadWork,
    failed: bool,
}

impl<'a, R: Read + Seek> WindowSweep<'a, R> {
    pub fn open(
        archive: &'a mut Archive<R>,
        request: Span,
        selection: &LaneSelection,
    ) -> Result<Self> {
        let lanes = selection.choose(archive.header().schema())?;
        let names = lanes
            .iter()
            .map(|&lane| archive.header().schema().names()[lane].clone())
            .collect();
        let cursor = archive.route(request)?;
        Ok(Self {
            archive,
            request,
            names,
            lanes,
            cursor,
            work: ReadWork::default(),
            failed: false,
        })
    }

    pub fn names(&self) -> &[String] {
        &self.names
    }

    pub fn work(&self) -> ReadWork {
        self.work
    }

    /// Finds the checkpoints that bracket `wanted` (a sub-span of the frame).
    /// Returns the stored-run index at or before the first intersecting run and
    /// the number of stored runs through the last intersecting one.
    fn bounds(
        meta: &FrameLane,
        table: &[Checkpoint],
        wanted: Span,
    ) -> Result<(u32, u32)> {
        let first = table
            .iter()
            .rev()
            .find(|checkpoint| checkpoint.tick <= wanted.start())
            .map_or(0, |checkpoint| checkpoint.run);
        // The stored run that ends a checkpoint tick also covers it; keep at
        // least one run so a boundary-only window still decodes its state.
        let count = table
            .iter()
            .find(|checkpoint| checkpoint.tick >= wanted.end())
            .map_or(meta.run_count, |checkpoint| checkpoint.run.max(first + 1))
            .saturating_sub(first);
        Ok((first, count.min(meta.run_count.saturating_sub(first))))
    }

    /// Decodes the selected lanes of a frame but only the stored runs that
    /// intersect the clipped request. The per-lane work is bounded by the
    /// checkpoint interval plus the intersected runs, not the whole block.
    pub fn read_part(&mut self, number: u32) -> Result<DecodedBlock> {
        let frame = self.archive.read_frame(number)?;
        self.work.add_frame(frame.byte_len());
        let physical = frame.span();
        let span = physical
            .intersection(self.request)
            .ok_or_else(|| Error::format("directory produced a frame outside the request"))?;
        let mut lanes = Vec::with_capacity(self.lanes.len());
        for &lane in &self.lanes {
            let meta = frame
                .lanes()
                .get(lane)
                .ok_or_else(|| Error::invalid("lane index outside frame"))?;
            let table = frame.checkpoints(lane)?;
            let (first, count) = Self::bounds(meta, &table, span)?;
            let data = frame.decode_lane_range_with(lane, &table, first, Some(count))?;
            let covered = match (data.lane.runs().first(), data.lane.runs().last()) {
                (Some(first_run), Some(last_run)) => last_run.span.end() - first_run.span.start(),
                _ => 0,
            };
            self.work.add_lane(data.bits_used, data.runs_used, covered);
            lanes.push(data.lane.slice(span)?);
        }
        Ok(DecodedBlock { number, physical_span: physical, span, lanes })
    }
}

impl<R: Read + Seek> Iterator for WindowSweep<'_, R> {
    type Item = Result<DecodedBlock>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.failed {
            return None;
        }
        let next = self.cursor.next()?;
        let result = self.read_part(next);
        if result.is_err() {
            self.failed = true;
        }
        Some(result)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Change {
    pub tick: u64,
    pub lane: usize,
    pub from: State,
    pub to: State,
}

pub struct ChangeSweep<'a, R> {
    input: WindowSweep<'a, R>,
    previous: Vec<Option<State>>,
    queue: std::vec::IntoIter<Change>,
}

impl<'a, R: Read + Seek> ChangeSweep<'a, R> {
    pub fn new(input: WindowSweep<'a, R>) -> Self {
        let lanes = input.names().len();
        Self { input, previous: vec![None; lanes], queue: Vec::new().into_iter() }
    }

    pub fn names(&self) -> &[String] {
        self.input.names()
    }

    pub fn work(&self) -> ReadWork {
        self.input.work()
    }

    fn prepare(&mut self, block: DecodedBlock) {
        let mut ready = Vec::new();
        for (index, lane) in block.lanes.iter().enumerate() {
            for run in lane.runs() {
                if let Some(from) = self.previous[index] {
                    if from != run.state {
                        ready.push(Change {
                            tick: run.span.start(),
                            lane: index,
                            from,
                            to: run.state,
                        });
                    }
                }
                self.previous[index] = Some(run.state);
            }
        }
        ready.sort_unstable_by_key(|item| (item.tick, item.lane));
        self.queue = ready.into_iter();
    }
}

impl<R: Read + Seek> Iterator for ChangeSweep<'_, R> {
    type Item = Result<Change>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(current) = self.queue.next() {
                return Some(Ok(current));
            }
            match self.input.next()? {
                Ok(block) => self.prepare(block),
                Err(error) => return Some(Err(error)),
            }
        }
    }
}
