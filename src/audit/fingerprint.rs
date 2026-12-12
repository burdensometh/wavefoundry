use crate::bitstream::Crc32;
use crate::channel::{Run, Span};
use crate::index::{Archive, ReadWork};
use crate::window::{LaneSelection, WindowSweep};
use crate::Result;
use std::io::{Read, Seek};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LaneStamp {
    pub logical_runs: u64,
    pub transition_crc32: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NamedStamp {
    pub name: String,
    pub stamp: LaneStamp,
}

#[derive(Debug)]
pub struct CaptureStamp {
    pub identity: String,
    pub clock_hz: u64,
    pub span: Span,
    pub lanes: Vec<NamedStamp>,
    pub work: ReadWork,
}

struct LogicalStamp {
    crc: Crc32,
    last: Option<Run>,
    runs: u64,
}

impl LogicalStamp {
    fn new(name: &str, span: Span, clock: u64) -> Self {
        let mut crc = Crc32::new();
        crc.update(b"WF-logical-v1");
        crc.update(&(name.len() as u32).to_le_bytes());
        crc.update(name.as_bytes());
        crc.update(&clock.to_le_bytes());
        crc.update(&span.start().to_le_bytes());
        crc.update(&span.end().to_le_bytes());
        Self { crc, last: None, runs: 0 }
    }

    fn update(&mut self, run: Run) -> Result<()> {
        match self.last {
            Some(prior) if prior.state == run.state && prior.span.end() == run.span.start() => {
                self.last = Some(Run::new(Span::new(prior.span.start(), run.span.end())?, prior.state));
            }
            prior => {
                if let Some(prior) = prior {
                    self.seal(prior);
                }
                self.last = Some(run);
            }
        }
        Ok(())
    }

    fn seal(&mut self, run: Run) {
        self.crc.update(&run.span.start().to_le_bytes());
        self.crc.update(&run.span.end().to_le_bytes());
        self.crc.update(&[run.state.code()]);
        self.runs += 1;
    }

    fn finish(mut self) -> LaneStamp {
        if let Some(run) = self.last.take() {
            self.seal(run);
        }
        LaneStamp { logical_runs: self.runs, transition_crc32: self.crc.finish() }
    }
}

/// Logical CRCs help locate accidental differences after reblocking. They are
/// diagnostics. Use exact logical comparison for equality.
pub fn fingerprint<R: Read + Seek>(
    archive: &mut Archive<R>,
    span: Span,
    selection: &LaneSelection,
) -> Result<CaptureStamp> {
    let schema = archive.header().schema();
    let identity = schema.identity().to_owned();
    let clock_hz = schema.clock().hz();
    let mut sweep = WindowSweep::open(archive, span, selection)?;
    let names = sweep.names().to_vec();
    let mut stamps: Vec<_> = names
        .iter()
        .map(|name| LogicalStamp::new(name, span, clock_hz))
        .collect();

    for piece in sweep.by_ref() {
        for (lane, stamp) in piece?.lanes.iter().zip(&mut stamps) {
            for &run in lane.runs() {
                stamp.update(run)?;
            }
        }
    }
    let mut lanes = names
        .into_iter()
        .zip(stamps)
        .map(|(name, stamp)| NamedStamp { name, stamp: stamp.finish() })
        .collect::<Vec<_>>();
    lanes.sort_unstable_by(|left, right| left.name.cmp(&right.name));
    Ok(CaptureStamp { identity, clock_hz, span, lanes, work: sweep.work() })
}
