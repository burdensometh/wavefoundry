use super::args::Arguments;
use super::report;
use crate::audit::{self, PrefixState};
use crate::index::Archive;
use crate::Result;
use std::io::Write;

pub(super) fn inspect(args: Arguments, output: &mut impl Write) -> Result<i32> {
    args.expect(1, &[])?;
    let archive = Archive::open(args.path(0))?;
    let header = archive.header();
    let schema = header.schema();
    writeln!(
        output, "capture identity={} clock={} span={} block={} blocks={} bytes={}",
        schema.identity(),
        schema.clock().hz(),
        header.span(),
        header.block_ticks(),
        header.block_count(),
        archive.len_bytes()
    )?;
    for (index, lane) in schema.names().iter().enumerate() {
        writeln!(output, "lane id={index} name={lane}")?;
    }
    Ok(0)
}

pub(super) fn blocks(args: Arguments, output: &mut impl Write) -> Result<i32> {
    args.expect(1, &["from", "limit"])?;
    let archive = Archive::open(args.path(0))?;
    let first = args.option_number("from")?.unwrap_or(0);
    let count = args.option_number("limit")?.unwrap_or(100);
    for entry in archive.entries().iter().skip(first).take(count) {
        writeln!(
            output, "block id={} span={} byte={} length={}",
            entry.number(), entry.span(), entry.offset(), entry.length()
        )?;
    }
    Ok(0)
}

pub(super) fn lanes(args: Arguments, output: &mut impl Write) -> Result<i32> {
    args.expect(2, &[])?;
    let mut archive = Archive::open(args.path(0))?;
    let index = args.number(1, "block")?;
    for info in audit::block_inventory(&mut archive, index)? {
        writeln!(
            output,
            "encoded block={} span={} lane={} bytes={}..{} bits={} runs={} crc={:08x}",
            info.block, info.span, info.lane, info.bytes.start, info.bytes.end,
            info.bits, info.runs, info.checksum
        )?;
    }
    Ok(0)
}

pub(super) fn verify(args: Arguments, output: &mut impl Write) -> Result<i32> {
    args.expect(1, &[])?;
    let mut archive = Archive::open(args.path(0))?;
    let report = audit::integrity(&mut archive)?;
    writeln!(
        output, "verified span={} blocks={} bytes={}",
        report.span, report.block_count, report.file_bytes
    )?;
    for (name, stats) in report.lanes {
        writeln!(
            output, "lane name={name} low={} high={} masked={} runs={}",
            stats.low, stats.high, stats.masked, stats.runs
        )?;
    }
    report::work(output, report.work)?;
    Ok(0)
}

pub(super) fn scan(args: Arguments, output: &mut impl Write) -> Result<i32> {
    args.expect(1, &[])?;
    match audit::verify_prefix(args.path(0))? {
        PrefixState::Sealed { frames, covered_end, bytes } => {
            writeln!(output, "scan sealed=true frames={frames} covered_end={covered_end} bytes={bytes}")?;
            Ok(0)
        }
        PrefixState::Prefix(prefix) => {
            writeln!(
                output,
                "scan sealed=false frames={} covered_end={} bytes={} intended={} issue={}",
                prefix.frames, prefix.covered_end, prefix.prefix_bytes, prefix.header.span(), prefix.issue
            )?;
            Ok(7)
        }
    }
}

pub(super) fn compare(args: Arguments, output: &mut impl Write) -> Result<i32> {
    args.expect(4, &["lanes", "first"])?;
    let mut left = Archive::open(args.path(0))?;
    let mut right = Archive::open(args.path(1))?;
    let span = args.span(2)?;
    let selection = args.lane_selection()?;
    if args.flag("first") {
        // Bounded earliest-difference scan: stops at the first confirmed
        // mismatch instead of decoding the whole window.
        let report = audit::first_difference(&mut left, &mut right, span, &selection)?;
        return super::firstdiff::render(&report, output);
    }
    let result = audit::compare(&mut left, &mut right, span, &selection)?;
    writeln!(output, "compare span={}", result.span)?;
    for lane in &result.lanes {
        writeln!(
            output, "comparison lane={} equal={} different={}",
            lane.name, lane.equal, lane.different
        )?;
    }
    if let Some(first) = result.first {
        writeln!(
            output, "first lane={} span={} left={} right={}",
            result.lanes[first.lane].name, first.span, first.left, first.right
        )?;
    }
    write!(output, "left ")?;
    report::work(&mut *output, result.left_work)?;
    write!(output, "right ")?;
    report::work(output, result.right_work)?;
    Ok(if result.first.is_some() { 8 } else { 0 })
}
