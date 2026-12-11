use crate::channel::{coverage, Coverage, Span};
use crate::index::{scan_prefix, Archive, PrefixReport, ReadWork};
use crate::{Error, Result};
use std::fs::File;
use std::io::{BufReader, Read, Seek};
use std::path::Path;

#[derive(Debug)]
pub struct IntegrityReport {
    pub span: Span,
    pub block_count: u32,
    pub file_bytes: u64,
    pub lanes: Vec<(String, Coverage)>,
    pub work: ReadWork,
}

pub fn integrity<R: Read + Seek>(archive: &mut Archive<R>) -> Result<IntegrityReport> {
    let span = archive.header().span();
    let names = archive.header().schema().names().to_vec();
    let block_count = archive.header().block_count();
    let mut previous = vec![None; names.len()];
    let mut counts = vec![Coverage::default(); names.len()];
    let mut work = ReadWork::default();

    for block in 0..block_count {
        let frame = archive.read_frame(block)?;
        work.add_frame(frame.byte_len());
        for (lane, summary) in counts.iter_mut().enumerate() {
            let name = names[lane].as_str();
            let data = frame.decode_lane(lane).map_err(|error| match error {
                Error::Format(message) => {
                    Error::Format(format!("block {block} lane {lane} ({name}): {message}"))
                }
                other => other,
            })?;
            work.add_lane(data.bits_used, data.runs_used, frame.span().len());

            let this = coverage(&data.lane);
            summary.low += this.low;
            summary.high += this.high;
            summary.masked += this.masked;
            summary.runs += this.runs;
            let runs = data.lane.runs();
            if previous[lane] == runs.first().map(|run| run.state) {
                summary.runs -= 1;
            }
            previous[lane] = runs.last().map(|run| run.state);
        }
        // Every lane payload has its own CRC and was fully decoded above;
        // this closes the remaining frame-wide seal over the header, lane
        // table, and payload bytes.
        frame.check_frame_checksum()?;
    }

    Ok(IntegrityReport {
        span,
        block_count,
        file_bytes: archive.len_bytes(),
        lanes: names.into_iter().zip(counts).collect(),
        work,
    })
}

#[derive(Debug)]
pub enum PrefixState {
    Sealed { frames: u32, covered_end: u64, bytes: u64 },
    Prefix(PrefixReport),
}

pub fn verify_prefix(path: impl AsRef<Path>) -> Result<PrefixState> {
    let path = path.as_ref();
    if let Ok(mut sealed) = Archive::open(path) {
        let block_count = sealed.header().block_count();
        if (0..block_count).all(|block| sealed.read_frame(block).and_then(|frame| frame.verify()).is_ok()) {
            return Ok(PrefixState::Sealed {
                frames: block_count,
                covered_end: sealed.header().span().end(),
                bytes: sealed.len_bytes(),
            });
        }
    }
    let reader = BufReader::new(File::open(path)?);
    Ok(PrefixState::Prefix(scan_prefix(reader)?))
}

