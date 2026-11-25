use super::args::Arguments;
use super::report;
use crate::audit;
use crate::channel::State;
use crate::encoder::{self, RecordingPolicy};
use crate::index::Archive;
use crate::window::{self, Coincidence, Outcome};
use crate::Result;
use std::io::Write;

pub(super) fn record(args: Arguments, output: &mut impl Write) -> Result<i32> {
    args.expect(4, &["lanes", "block", "prefix", "flush-every"])?;
    let mut source = Archive::open(args.path(0))?;
    let block = args.block_ticks(Some(source.header().block_ticks()))?;
    let policy = RecordingPolicy { flush_every: args.option_number("flush-every")?.unwrap_or(1) };
    let (record, work) = encoder::replay(
        &mut source,
        args.span(1)?,
        &args.lane_selection()?,
        args.path(3),
        block,
        args.option_number("prefix")?,
        policy,
    )?;
    if let Some(confirm) = record.last_confirmed {
        writeln!(
            output,
            "record state={:?} confirmed_blocks={} confirmed_end={}",
            record.state, confirm.blocks, confirm.covered_end
        )?;
    }
    report::pack(&mut *output, record.progress)?;
    report::work(output, work)?;
    Ok(0)
}

pub(super) fn coincidence(args: Arguments, output: &mut impl Write) -> Result<i32> {
    args.expect(4, &["lanes"])?;
    let mut source = Archive::open(args.path(0))?;
    let report = window::coincidence(
        &mut source, args.span(1)?, &args.lane_selection()?, args.number(3, "threshold")?
    )?;
    writeln!(
        output, "coincidence lanes={} threshold={} confirmed={} rejected={} unresolved={}",
        report.names.join(","), report.threshold, report.confirmed_ticks,
        report.rejected_ticks, report.unresolved_ticks
    )?;
    for event in report.ranges {
        let state = match event.state {
            Coincidence::Confirmed => "confirmed",
            Coincidence::Rejected => "rejected",
            Coincidence::Unresolved => "unresolved",
        };
        writeln!(
            output, "interval span={} state={state} high={} masked={}",
            event.span, event.known_high, event.masked
        )?;
    }
    report::work(output, report.work)?;
    Ok(0)
}

pub(super) fn fingerprint(args: Arguments, output: &mut impl Write) -> Result<i32> {
    args.expect(3, &["lanes"])?;
    let mut source = Archive::open(args.path(0))?;
    let value = audit::fingerprint(&mut source, args.span(1)?, &args.lane_selection()?)?;
    writeln!(
        output, "fingerprint capture={} hz={} span={}",
        value.identity, value.clock_hz, value.span
    )?;
    for lane in value.lanes {
        writeln!(
            output, "stamp lane={} runs={} crc={:08x}",
            lane.name, lane.stamp.logical_runs, lane.stamp.transition_crc32
        )?;
    }
    report::work(output, value.work)?;
    Ok(0)
}

fn known(level: Option<State>) -> String {
    level.map_or_else(|| "outside".to_owned(), |state| state.to_string())
}

pub(super) fn gaps(args: Arguments, output: &mut impl Write) -> Result<i32> {
    args.expect(3, &["lanes", "minimum"])?;
    let mut source = Archive::open(args.path(0))?;
    let minimum = args.option_number("minimum")?.unwrap_or(1);
    let result = audit::gaps(&mut source, args.span(1)?, &args.lane_selection()?, minimum)?;
    for gap in result.gaps {
        let name = &result.names[gap.lane];
        writeln!(
            output, "gap lane={name} span={} before={} after={}",
            gap.span, known(gap.prior), known(gap.after)
        )?;
    }
    report::work(output, result.work)?;
    Ok(0)
}

pub(super) fn latency(args: Arguments, output: &mut impl Write) -> Result<i32> {
    args.expect(6, &[])?;
    let mut source = Archive::open(args.path(0))?;
    let request = args.text(3, "request lane")?;
    let response = args.text(4, "response lane")?;
    let limit = args.number(5, "response timeout")?;
    let report = window::latency(&mut source, args.span(1)?, request, response, limit)?;
    writeln!(
        output, "latency request={request} response={response} unsolicited={}", report.unsolicited
    )?;
    for exchange in report.exchanges {
        write!(output, "exchange request={} deadline={} ", exchange.request, exchange.deadline)?;
        match exchange.outcome {
            Outcome::Received { tick } => {
                writeln!(output, "outcome=received tick={tick} elapsed={}", tick - exchange.request)?;
            }
            Outcome::Masked { tick } => writeln!(output, "outcome=masked tick={tick}")?,
            Outcome::TimedOut => writeln!(output, "outcome=timeout")?,
            Outcome::WindowEnded => writeln!(output, "outcome=window-ended")?,
        }
    }
    report::work(output, report.work)?;
    Ok(0)
}

pub(super) fn hunks(args: Arguments, output: &mut impl Write) -> Result<i32> {
    args.expect(4, &["lanes"])?;
    let mut reference = Archive::open(args.path(0))?;
    let mut actual = Archive::open(args.path(1))?;
    let result = audit::hunks(&mut reference, &mut actual, args.span(2)?, &args.lane_selection()?)?;
    for row in &result.hunks {
        writeln!(
            output, "hunk lane={} span={} reference={} actual={}",
            result.names[row.lane], row.span, row.reference, row.actual
        )?;
    }
    write!(output, "reference ")?;
    report::work(&mut *output, result.reference_work)?;
    write!(output, "actual ")?;
    report::work(output, result.actual_work)?;
    Ok(if result.hunks.is_empty() { 0 } else { 8 })
}

pub(super) fn loss(args: Arguments, output: &mut impl Write) -> Result<i32> {
    args.expect(3, &["lanes"])?;
    let mut source = Archive::open(args.path(0))?;
    let value = audit::loss(&mut source, args.span(1)?, &args.lane_selection()?)?;
    writeln!(
        output, "loss span={} concurrent={} peak_lanes={}",
        value.span, value.concurrent_ticks, value.maximum_concurrent_lanes
    )?;
    for lane in value.lanes {
        let longest = lane.longest.map_or_else(|| "none".to_owned(), |span| span.to_string());
        writeln!(
            output, "loss_lane lane={} masked={} intervals={} longest={longest} leading={} trailing={}",
            lane.lane, lane.masked_ticks, lane.count, lane.leading, lane.trailing
        )?;
    }
    report::work(output, value.work)?;
    Ok(0)
}

pub(super) fn stability(args: Arguments, output: &mut impl Write) -> Result<i32> {
    args.expect(5, &[])?;
    let mut source = Archive::open(args.path(0))?;
    let span = args.span(1)?;
    let lane = args.text(3, "lane")?;
    let settle = args.number(4, "settling duration")?;
    let value = window::stability(&mut source, span, lane, settle)?;
    writeln!(output, "stability lane={} settle={}", value.lane, value.settle_ticks)?;
    for region in value.regions {
        writeln!(output, "region span={} state={:?}", region.span, region.state)?;
    }
    report::work(output, value.work)?;
    Ok(0)
}
