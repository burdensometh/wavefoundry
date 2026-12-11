use super::args::Arguments;
use super::report;
use crate::channel::Span;
use crate::handoff::fetch_prefix;
use crate::index::Archive;
use crate::window::{self, Window};
use crate::{Error, Result};
use std::fs::File;
use std::io::{BufReader, Write};

fn report_query_command(
    command: &str,
    capture: &crate::channel::Capture,
    minimum: u64,
    output: &mut impl Write,
) -> Result<()> {
    let names = capture.schema().names();
    match command {
        "window" => report::window(output, capture)?,
        "edges" => {
            for edge in window::edges(capture) {
                writeln!(
                    output, "edge tick={} lane={} from={} to={}",
                    edge.tick, names[edge.lane], edge.previous, edge.next
                )?;
            }
        }
        "weave" => {
            writeln!(output, "weave lanes={}", names.join(","))?;
            for frame in window::weave(capture)? {
                let states = frame.states.iter().map(|state| state.to_string()).collect::<Vec<_>>();
                writeln!(output, "band span={} states={}", frame.span, states.join(","))?;
            }
        }
        "pulses" => {
            if minimum == 0 {
                return Err(Error::invalid("minimum pulse length must be positive"));
            }
            for pulse in window::high_fragments(capture, minimum) {
                writeln!(
                    output, "pulse lane={} span={} length={}",
                    names[pulse.lane], pulse.span, pulse.span.len()
                )?;
            }
        }
        _ => unreachable!("dispatch selects a query command"),
    }
    Ok(())
}

/// When a file has no sealed directory (an interrupted recording), serve the
/// window from its verified prefix and make every missing segment explicit.
fn prefix_window_fallback(
    args: &Arguments,
    span: Span,
    selection: &crate::window::LaneSelection,
    output: &mut impl Write,
) -> Result<i32> {
    let path = args.path(0);
    let mut reader = BufReader::new(File::open(path)?);
    let result = fetch_prefix(&mut reader, span, selection)?;
    if let Some(capture) = &result.capture {
        let minimum = args.option_number("minimum")?.unwrap_or(1);
        report_query_command(args.command(), capture, minimum, output)?;
    } else {
        writeln!(output, "window capture=- span={span} lanes={}", match selection {
            crate::window::LaneSelection::All => "*".to_owned(),
            crate::window::LaneSelection::Names(names) => names.join(","),
        })?;
        writeln!(output, "no verified ticks inside requested window")?;
    }
    for missing in &result.missing {
        writeln!(output, "missing span={missing}")?;
    }
    report::work(output, result.work)?;
    // The query was answered from a valid unsealed prefix; 7 is the documented
    // exit code for a valid unsealed prefix report.
    Ok(if result.missing.is_empty() { 0 } else { 7 })
}

pub(super) fn window(args: Arguments, output: &mut impl Write) -> Result<i32> {
    let allowed: &[&str] = if args.command() == "pulses" { &["lanes", "minimum"] } else { &["lanes"] };
    args.expect(3, allowed)?;
    let span = args.span(1)?;
    let selection = args.lane_selection()?;

    match Archive::open(args.path(0)) {
        Ok(mut archive) => {
            let Window { capture, work } = window::fetch(&mut archive, span, &selection)?;
            let minimum = args.option_number("minimum")?.unwrap_or(1);
            report_query_command(args.command(), &capture, minimum, output)?;
            report::work(output, work)?;
            Ok(0)
        }
        // No directory/trailer (or otherwise unsealed original): query the
        // contiguous verified prefix directly and report the missing tail.
        Err(_) => prefix_window_fallback(&args, span, &selection, output),
    }
}

pub(super) fn state(args: Arguments, output: &mut impl Write) -> Result<i32> {
    args.expect(2, &["lanes"])?;
    let tick = args.number(1, "tick")?;
    let span = Span::from_length(tick, 1)?;
    let selection = args.lane_selection()?;

    match Archive::open(args.path(0)) {
        Ok(mut archive) => {
            let result = window::fetch(&mut archive, span, &selection)?;
            let names = result.capture.schema().names();
            for (name, lane) in names.iter().zip(result.capture.lanes()) {
                let value = lane.runs()[0].state;
                writeln!(output, "state tick={tick} lane={name} value={value}")?;
            }
            report::work(output, result.work)?;
            Ok(0)
        }
        Err(_) => {
            let path = args.path(0);
            let mut reader = BufReader::new(File::open(path)?);
            let result = fetch_prefix(&mut reader, span, &selection)?;
            if let Some(capture) = &result.capture {
                let names = capture.schema().names();
                for (name, lane) in names.iter().zip(capture.lanes()) {
                    let value = lane.runs()[0].state;
                    writeln!(output, "state tick={tick} lane={name} value={value}")?;
                }
            } else {
                writeln!(output, "state tick={tick} lane=* value=missing")?;
            }
            for missing in &result.missing {
                writeln!(output, "missing span={missing}")?;
            }
            report::work(output, result.work)?;
            Ok(if result.missing.is_empty() { 0 } else { 7 })
        }
    }
}
