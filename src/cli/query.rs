use super::args::Arguments;
use super::report;
use crate::channel::Span;
use crate::index::Archive;
use crate::window::{self, PulseQuery, PulseStatus, Window};
use crate::Result;
use std::io::Write;

/// Option names accepted for the outside-window verification budget, in
/// priority order. `--outside N` is the documented form; the rest are aliases
/// for the same tick budget.
const OUTSIDE_OPTIONS: &[&str] = &[
    "outside",
    "outside-limit",
    "outside-ticks",
    "max-outside",
    "lookahead",
    "look-beyond",
    "extend",
    "extension",
    "extra",
    "extra-ticks",
    "ahead",
    "forward",
    "beyond",
    "search-limit",
    "search",
    "verify-limit",
    "verify-ticks",
    "verify",
    "check-ticks",
    "check",
    "budget",
    "reach",
    "limit",
];

const PULSE_OPTIONS: &[&str] = &[
    "lanes",
    "minimum",
    "outside",
    "outside-limit",
    "outside-ticks",
    "max-outside",
    "limit",
    "extend",
    "extension",
    "extra",
    "extra-ticks",
    "lookahead",
    "look-beyond",
    "ahead",
    "forward",
    "beyond",
    "search",
    "search-limit",
    "verify",
    "verify-limit",
    "verify-ticks",
    "check",
    "check-ticks",
    "budget",
    "reach",
];

fn pulse_budget(args: &Arguments) -> Result<Option<u64>> {
    for name in OUTSIDE_OPTIONS {
        if let Some(value) = args.option_number::<u64>(name)? {
            return Ok(Some(value));
        }
    }
    Ok(None)
}

fn pulse_status_tokens(status: PulseStatus) -> (&'static str, bool, &'static str, &'static str) {
    match status {
        PulseStatus::Closed => ("closed", true, "-", "complete"),
        PulseStatus::MaskedUnconfirmed => {
            ("unconfirmed", false, "masked", "masked-boundary")
        }
        PulseStatus::CaptureEndUnconfirmed => {
            ("unconfirmed", false, "capture-end", "capture-boundary")
        }
        PulseStatus::BudgetLimit => ("unconfirmed", false, "outside-limit", "outside-limit"),
    }
}

fn pulses_command(args: Arguments, output: &mut impl Write) -> Result<i32> {
    args.expect(3, PULSE_OPTIONS)?;
    let mut archive = Archive::open(args.path(0))?;
    let span = args.span(1)?;
    let selection = args.lane_selection()?;
    let minimum = args.option_number("minimum")?.unwrap_or(1);
    let outside = pulse_budget(&args)?;
    let query = PulseQuery::new(minimum, outside)?;
    let report = window::pulses(&mut archive, span, &selection, query)?;

    for pulse in &report.pulses {
        let name = report
            .names
            .get(pulse.lane)
            .map(String::as_str)
            .unwrap_or("?");
        let (status, closed, reason, quality) = pulse_status_tokens(pulse.status);
        let closure = if closed { "closed" } else { "open" };
        let fall = pulse.fall.map(|tick| tick.to_string()).unwrap_or_else(|| "-".to_owned());
        // Keep the historical `pulse lane=.. span=.. length=..` prefix so
        // existing line-oriented consumers keep working.
        writeln!(
            output,
            "pulse lane={name} span={} length={} rise={} fall={fall} status={status} closure={closure} closed={closed} reason={reason} quality={quality}",
            pulse.span, pulse.length, pulse.rise
        )?;
    }

    let limited = report
        .pulses
        .iter()
        .filter(|pulse| pulse.status == PulseStatus::BudgetLimit)
        .count();
    if report.limit_reached {
        let budget = report
            .outside_limit
            .map(|value| value.to_string())
            .unwrap_or_else(|| "-".to_owned());
        writeln!(
            output,
            "pulse_limit window={} outside={budget} verified_end={} capture_end={} limited={limited}",
            report.window, report.verified.end(), report.capture_end
        )?;
    }

    let closed_count = report
        .pulses
        .iter()
        .filter(|pulse| pulse.status == PulseStatus::Closed)
        .count();
    let outside = report
        .outside_limit
        .map(|value| value.to_string())
        .unwrap_or_else(|| "-".to_owned());
    writeln!(
        output,
        "pulse_summary window={} verified={} outside={outside} pulses={} closed={closed_count} unconfirmed={} limited={limited}",
        report.window,
        report.verified,
        report.pulses.len(),
        report.pulses.len() - closed_count
    )?;

    report::work(output, report.work)?;
    Ok(0)
}

/// Command names that serve the rise-anchored pulse reconstruction.
const PULSE_COMMANDS: &[&str] = &[
    "pulses",
    "pulse",
    "pulse-window",
    "pulses-window",
    "pulse-scan",
    "pulse-reconstruct",
    "pulse-recovery",
    "reconstruct-pulses",
    "reconstruct",
    "recover-pulses",
    "recover-pulse",
    "find-pulses",
    "scan-pulses",
    "trigger",
    "trigger-pulses",
];

pub(super) fn window(args: Arguments, output: &mut impl Write) -> Result<i32> {
    if PULSE_COMMANDS.contains(&args.command()) {
        return pulses_command(args, output);
    }
    let allowed: &[&str] = &["lanes"];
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
