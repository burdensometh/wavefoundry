use crate::channel::{coverage, Span};
use crate::index::{Archive, ReadWork};
use crate::Result;
use std::io::{Read, Seek};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameLoad {
    pub number: u32,
    pub span: Span,
    pub bytes: u64,
    pub lane_payload_bytes: u64,
    pub stored_runs: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LaneProfile {
    pub name: String,
    pub payload_bytes: u64,
    pub bits: u64,
    pub stored_runs: u64,
    pub logical_runs: u64,
    pub leading_same_as_previous: u64,
    pub fully_masked_frames: u32,
    pub busiest_block: u32,
    pub peak_runs: u32,
}

impl LaneProfile {
    fn blank(name: String) -> Self {
        Self {
            name,
            payload_bytes: 0,
            bits: 0,
            stored_runs: 0,
            logical_runs: 0,
            leading_same_as_previous: 0,
            fully_masked_frames: 0,
            busiest_block: 0,
            peak_runs: 0,
        }
    }
}

#[derive(Debug)]
pub struct StorageProfile {
    pub span: Span,
    pub container_bytes: u64,
    pub frame_bytes: u64,
    pub lane_bytes: u64,
    pub header_and_directory_bytes: u64,
    pub largest: FrameLoad,
    pub lanes: Vec<LaneProfile>,
    pub work: ReadWork,
}

pub fn profile<R: Read + Seek>(archive: &mut Archive<R>) -> Result<StorageProfile> {
    let span = archive.header().span();
    let mut lanes = archive
        .header()
        .schema()
        .names()
        .iter()
        .cloned()
        .map(LaneProfile::blank)
        .collect::<Vec<_>>();
    let mut previous = vec![None; lanes.len()];
    let mut most_expensive: Option<FrameLoad> = None;
    let mut frame_bytes = 0;
    let mut lane_bytes = 0;
    let mut work = ReadWork::default();

    for number in 0..archive.header().block_count() {
        let frame = archive.read_frame(number)?;
        let bytes = frame.byte_len() as u64;
        let mut row = FrameLoad {
            number, span: frame.span(), bytes, lane_payload_bytes: 0, stored_runs: 0,
        };
        work.add_frame(frame.byte_len());
        frame_bytes += bytes;

        for (lane, (meta, totals)) in frame.lanes().iter().zip(&mut lanes).enumerate() {
            let decoded = frame.decode_lane(lane)?;
            let compressed = meta.range().len() as u64;
            let counts = coverage(&decoded.lane);
            let observed_first = decoded.lane.runs().first().map(|run| run.state);
            let continued = previous[lane].is_some() && previous[lane] == observed_first;
            previous[lane] = decoded.lane.runs().last().map(|run| run.state);

            work.add_lane(decoded.bits_used, decoded.runs_used, frame.span().len());
            row.lane_payload_bytes += compressed;
            row.stored_runs += counts.runs;
            lane_bytes += compressed;
            totals.payload_bytes += compressed;
            totals.bits += u64::from(decoded.bits_used);
            totals.stored_runs += counts.runs;
            totals.logical_runs += counts.runs - continued as u64;
            totals.leading_same_as_previous += continued as u64;
            if counts.masked == frame.span().len() {
                totals.fully_masked_frames += 1;
            }
            if decoded.runs_used > totals.peak_runs {
                totals.peak_runs = decoded.runs_used;
                totals.busiest_block = number;
            }
        }

        if most_expensive.map_or(true, |peak| row.bytes > peak.bytes) {
            most_expensive = Some(row);
        }
    }

    let container_bytes = archive.len_bytes();
    Ok(StorageProfile {
        span,
        container_bytes,
        frame_bytes,
        lane_bytes,
        header_and_directory_bytes: container_bytes - frame_bytes,
        largest: most_expensive.expect("a valid header always spans at least one frame"),
        lanes,
        work,
    })
}
