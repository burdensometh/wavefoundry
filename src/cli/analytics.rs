use super::args::Arguments;
use super::report;
use crate::audit;
use crate::encoder::{pack, publish, PackOptions, PublishMode, Seal};
use crate::index::Archive;
use crate::window::{self, CombineMode, EpisodeQuality, GateOptions, Strobe};
use crate::{Error, Result};
use std::io::Write;

pub(super) fn activity(args: Arguments, output: &mut impl Write) -> Result<i32> {
    args.expect(4, &["lanes"])?;
    let mut archive = Archive::open(args.path(0))?;
    let span = args.span(1)?;
    let width = args.number(3, "bucket width")?;
    let selected = args.lane_selection()?;
    let result = window::activity(&mut archive, span, &selected, width)?;

    for bucket in result.buckets {
        for (name, row) in result.names.iter().zip(bucket.lanes) {
            writeln!(
                output,
                "activity span={} lane={name} low={} high={} masked={} rising={} falling={} masked_edges={}",
                bucket.span, row.low, row.high, row.masked, row.rising, row.falling, row.masked_edges
            )?;
        }
    }
    report::work(output, result.work)?;
    Ok(0)
}

pub(super) fn bus(args: Arguments, output: &mut impl Write) -> Result<i32> {
    args.expect(6, &[])?;
    let mut archive = Archive::open(args.path(0))?;
    let span = args.span(1)?;
    let strobe = args.text(3, "strobe lane")?;
    let direction = match args.text(4, "strobe direction")? {
        "rise" => Strobe::Rising,
        "fall" => Strobe::Falling,
        other => return Err(Error::Usage(format!("unknown strobe direction {other}"))),
    };
    let lanes = args.text(5, "bus data lanes")?.split(',').map(str::to_owned).collect::<Vec<_>>();
    let result = window::sample_bus(&mut archive, span, strobe, &lanes, direction)?;

    writeln!(output, "bus strobe={strobe} lanes={}", lanes.join(","))?;
    for word in result.words {
        writeln!(output, "word tick={} value={:x} known={:x}", word.tick, word.value, word.known)?;
    }
    report::work(output, result.work)?;
    Ok(0)
}

pub(super) fn episodes(args: Arguments, output: &mut impl Write) -> Result<i32> {
    args.expect(4, &["minimum"])?;
    let mut archive = Archive::open(args.path(0))?;
    let span = args.span(1)?;
    let lane = args.text(3, "episode lane")?;
    let minimum = args.option_number("minimum")?.unwrap_or(1);
    let result = window::episodes(&mut archive, span, lane, minimum)?;
    for item in result.high {
        let quality = match item.quality {
            EpisodeQuality::Complete => "complete",
            EpisodeQuality::QueryBoundary => "query-boundary",
            EpisodeQuality::MaskedBoundary => "masked-boundary",
        };
        writeln!(output, "episode lane={} span={} quality={quality}", result.lane, item.span)?;
    }
    report::work(output, result.work)?;
    Ok(0)
}

pub(super) fn gate(args: Arguments, output: &mut impl Write) -> Result<i32> {
    args.expect(7, &["lanes", "block"])?;
    let mut archive = Archive::open(args.path(0))?;
    let span = args.span(1)?;
    let mode = match args.text(3, "gate mode")? {
        "all" => CombineMode::AllHigh,
        "any" => CombineMode::AnyHigh,
        "odd" => CombineMode::OddHigh,
        other => return Err(Error::Usage(format!("unknown gate mode {other}"))),
    };
    let dwell = args.number(4, "minimum high duration")?;
    let lane = args.text(5, "output lane")?;
    let selected = args.lane_selection()?;
    let result = window::gate(&mut archive, span, &selected, GateOptions { mode, dwell, lane })?;
    let options = PackOptions {
        block_ticks: args.block_ticks(Some(archive.header().block_ticks()))?,
        seal: Seal::Complete,
    };
    let saved = publish(args.path(6), PublishMode::CreateNew, |out| {
        pack(out, &result.capture, options)
    })?;
    report::pack(&mut *output, saved)?;
    report::work(output, result.work)?;
    Ok(0)
}

pub(super) fn profile(args: Arguments, output: &mut impl Write) -> Result<i32> {
    args.expect(1, &[])?;
    let mut archive = Archive::open(args.path(0))?;
    let value = audit::profile(&mut archive)?;
    writeln!(
        output,
        "profile span={} container_bytes={} frame_bytes={} lane_bytes={} header_directory_bytes={}",
        value.span, value.container_bytes, value.frame_bytes, value.lane_bytes, value.header_and_directory_bytes
    )?;
    let peak = value.largest;
    writeln!(
        output, "largest block={} span={} bytes={} lane_bytes={} runs={}",
        peak.number, peak.span, peak.bytes, peak.lane_payload_bytes, peak.stored_runs
    )?;
    for lane in value.lanes {
        writeln!(
            output,
            "profile_lane name={} bytes={} bits={} stored_runs={} logical_runs={} continuous_seams={} masked_frames={} busiest_block={} peak_runs={}",
            lane.name, lane.payload_bytes, lane.bits, lane.stored_runs, lane.logical_runs,
            lane.leading_same_as_previous, lane.fully_masked_frames, lane.busiest_block, lane.peak_runs
        )?;
    }
    report::work(output, value.work)?;
    Ok(0)
}
