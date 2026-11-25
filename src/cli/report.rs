use crate::channel::{coverage, Capture};
use crate::encoder::PackReport;
use crate::index::ReadWork;
use crate::Result;
use std::io::Write;

pub(super) fn work(mut output: impl Write, work: ReadWork) -> Result<()> {
    writeln!(
        output,
        "work frames={} bytes={} lane_bytes={} bits={} runs={} ticks={}",
        work.frames, work.bytes, work.lane_bytes, work.bits, work.runs, work.ticks
    )?;
    Ok(())
}

pub(super) fn pack(mut output: impl Write, report: PackReport) -> Result<()> {
    writeln!(
        output,
        "pack sealed={} blocks={} bytes={} covered_end={}",
        report.sealed, report.blocks, report.bytes, report.covered_end
    )?;
    Ok(())
}

pub(super) fn window(mut output: impl Write, capture: &Capture) -> Result<()> {
    writeln!(
        output,
        "window capture={} clock={} span={} lanes={}",
        capture.schema().identity(),
        capture.schema().clock().hz(),
        capture.span(),
        capture.schema().names().join(",")
    )?;
    for (name, lane) in capture.schema().names().iter().zip(capture.lanes()) {
        let counts = coverage(lane);
        writeln!(
            output, "lane name={name} low={} high={} masked={} runs={}",
            counts.low, counts.high, counts.masked, counts.runs
        )?;
        for run in lane.runs() {
            writeln!(output, "run lane={name} span={} state={}", run.span, run.state)?;
        }
    }
    Ok(())
}
