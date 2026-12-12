use super::LaneSelection;
use crate::channel::{Lane, Span, State};
use crate::encoder::Frame;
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

    /// Number of the routed frame the next [`Iterator::next`] call will read,
    /// without consuming the cursor or touching the archive.
    pub fn peek_number(&self) -> Option<u32> {
        self.cursor.clone().next()
    }

    fn decode(&mut self, frame: Frame) -> Result<DecodedBlock> {
        let span = frame
            .span()
            .intersection(self.request)
            .ok_or_else(|| Error::format("directory produced a frame outside the request"))?;
        self.work.add_frame(frame.byte_len());
        let mut lanes = Vec::with_capacity(self.lanes.len());
        for &lane in &self.lanes {
            let data = frame.decode_lane(lane)?;
            self.work.add_lane(data.bits_used, data.runs_used, frame.span().len());
            lanes.push(data.lane.slice(span)?);
        }
        Ok(DecodedBlock { number: frame.number(), physical_span: frame.span(), span, lanes })
    }
}

impl<R: Read + Seek> Iterator for WindowSweep<'_, R> {
    type Item = Result<DecodedBlock>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.failed {
            return None;
        }
        let next = self.cursor.next()?;
        let result = self.archive.read_frame(next).and_then(|frame| self.decode(frame));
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
