use super::args::Arguments;
use super::report;
use crate::audit::{self, FirstDiffReport};
use crate::index::Archive;
use crate::Result;
use std::io::Write;

/// Render a [`FirstDiffReport`] in the repository's `key=value` style and
/// return the process exit code for the outcome: `0` equal, `8` difference,
/// or the captured integrity/I/O exit code when the scan is undetermined.
pub(super) fn render(report: &FirstDiffReport, output: &mut impl Write) -> Result<i32> {
    writeln!(output, "firstdiff span={} order={}", report.span, report.names.join(","))?;
    match &report.outcome {
        audit::FirstDiffOutcome::Difference(difference) => {
            writeln!(output, "status=difference")?;
            writeln!(
                output,
                "first tick={} lane={} name={} span={} left={} right={} block_left={} block_right={}",
                difference.tick,
                difference.original_lane,
                difference.lane_name,
                difference.span,
                difference.left,
                difference.right,
                difference.left_block,
                difference.right_block
            )?;
            // Every tick before the reported tick was confirmed equal on all
            // selected lanes; the answer segment itself is fully decoded.
            writeln!(output, "verified reached={}", difference.tick)?;
            write!(output, "left ")?;
            report::work(&mut *output, report.left_work)?;
            write!(output, "right ")?;
            report::work(output, report.right_work)?;
            Ok(8)
        }
        audit::FirstDiffOutcome::Equal(verified) => {
            writeln!(output, "status=equal verified={verified}")?;
            write!(output, "left ")?;
            report::work(&mut *output, report.left_work)?;
            write!(output, "right ")?;
            report::work(output, report.right_work)?;
            Ok(0)
        }
        audit::FirstDiffOutcome::Undetermined(bad) => {
            let block = bad.block.map_or_else(|| "-".to_owned(), |block| block.to_string());
            writeln!(
                output,
                "status=undetermined reached={} side={} block={} code={} reason={}",
                bad.reached, bad.side, block, bad.code, bad.reason
            )?;
            write!(output, "left ")?;
            report::work(&mut *output, report.left_work)?;
            write!(output, "right ")?;
            report::work(output, report.right_work)?;
            Ok(bad.exit_code)
        }
    }
}

pub(super) fn firstdiff(args: Arguments, output: &mut impl Write) -> Result<i32> {
    args.expect(4, &["lanes"])?;
    let mut left = Archive::open(args.path(0))?;
    let mut right = Archive::open(args.path(1))?;
    let span = args.span(2)?;
    let report = audit::first_difference(&mut left, &mut right, span, &args.lane_selection()?)?;
    render(&report, output)
}
