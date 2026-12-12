use super::args::Arguments;
use super::report;
use crate::channel::Span;
use crate::index::Archive;
use crate::window::{self, Window};
use crate::{Error, Result};
use std::io::Write;

pub(super) fn window(args: Arguments, output: &mut impl Write) -> Result<i32> {
    let allowed: &[&str] = if args.command() == "pulses" { &["lanes", "minimum"] } else { &["lanes"] };
    args.expect(3, allowed)?;
    let mut archive = Archive::open(args.path(0))?;
    let Window { capture, work } = window::fetch(&mut archive, args.span(1)?, &args.lane_selection()?)?;
    let names = capture.schema().names();

    match args.command() {
        "window" => report::window(&mut *output, &capture)?,
        "edges" => {
            for edge in window::edges(&capture) {
                writeln!(
                    output, "edge tick={} lane={} from={} to={}",
                    edge.tick, names[edge.lane], edge.previous, edge.next
                )?;
            }
        }
        "weave" => {
            writeln!(output, "weave lanes={}", names.join(","))?;
            for frame in window::weave(&capture)? {
                let states = frame.states.iter().map(|state| state.to_string()).collect::<Vec<_>>();
                writeln!(output, "band span={} states={}", frame.span, states.join(","))?;
            }
        }
        "pulses" => {
            let minimum = args.option_number("minimum")?.unwrap_or(1);
            if minimum == 0 {
                return Err(Error::invalid("minimum pulse length must be positive"));
            }
            for pulse in window::high_fragments(&capture, minimum) {
                writeln!(
                    output, "pulse lane={} span={} length={}",
                    names[pulse.lane], pulse.span, pulse.span.len()
                )?;
            }
        }
        _ => unreachable!("dispatch selects a query command"),
    }
    report::work(output, work)?;
    Ok(0)
}

pub(super) fn state(args: Arguments, output: &mut impl Write) -> Result<i32> {
    args.expect(2, &["lanes"])?;
    let tick = args.number(1, "tick")?;
    let mut archive = Archive::open(args.path(0))?;
    let span = Span::from_length(tick, 1)?;
    let result = window::fetch(&mut archive, span, &args.lane_selection()?)?;
    let names = result.capture.schema().names();
    for (name, lane) in names.iter().zip(result.capture.lanes()) {
        let value = lane.runs()[0].state;
        writeln!(output, "state tick={tick} lane={name} value={value}")?;
    }
    report::work(output, result.work)?;
    Ok(0)
}
