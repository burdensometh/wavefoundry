mod analytics;
mod args;
mod capture;
mod inspect;
mod operations;
mod query;
mod report;

use crate::{Error, Result};
use args::Arguments;
use std::ffi::OsString;
use std::io::{self, Write};

const HELP: &str = "WaveFoundry pulse archive
  pack TEXT ARCHIVE [--block N] [--prefix N] [--replace]
  ingest EVENTS ARCHIVE [--block N] [--prefix N] [--replace]
  unpack ARCHIVE [--lanes A,B]
  inspect ARCHIVE
  blocks ARCHIVE [--from N] [--limit N]
  lanes ARCHIVE BLOCK
  verify ARCHIVE
  scan ARCHIVE
  window ARCHIVE START END [--lanes A,B]
  edges ARCHIVE START END [--lanes A,B]
  weave ARCHIVE START END [--lanes A,B]
  pulses ARCHIVE START END [--lanes A,B] [--minimum N] [--outside N]
  pulse|trigger ARCHIVE START END [--lanes A,B] [--minimum N] [--outside N]
    Pulse attribution uses the rising edge inside START END; full spans use
    the real rise/fall ticks. --outside N verifies at most N ticks past END;
    unclosed pulses are marked open and a budget stop is reported as pulse_limit.
  state ARCHIVE TICK [--lanes A,B]
  record SOURCE START END OUTPUT [--lanes A,B] [--block N] [--prefix N] [--flush-every N]
  coincidence ARCHIVE START END THRESHOLD [--lanes A,B]
  fingerprint ARCHIVE START END [--lanes A,B]
  gaps ARCHIVE START END [--lanes A,B] [--minimum N]
  loss ARCHIVE START END [--lanes A,B]
  stability ARCHIVE START END LANE SETTLE
  latency ARCHIVE START END REQUEST RESPONSE TIMEOUT
  hunks REFERENCE ACTUAL START END [--lanes A,B]
  activity ARCHIVE START END BUCKET_WIDTH [--lanes A,B]
  bus ARCHIVE START END STROBE rise|fall DATA_LANES
  episodes ARCHIVE START END LANE [--minimum N]
  gate ARCHIVE START END all|any|odd DWELL OUTPUT_LANE OUTPUT [--lanes A,B] [--block N]
  profile ARCHIVE
  compare LEFT RIGHT START END [--lanes A,B]
  clip ARCHIVE START END OUTPUT [--lanes A,B] [--block N]
  repack ARCHIVE OUTPUT [--block N] [--replace]
  append LEFT RIGHT OUTPUT [--block N]
  join LEFT RIGHT OUTPUT IDENTITY [--block N]
  retime ARCHIVE HZ OUTPUT [--block N]
  shift ARCHIVE OFFSET OUTPUT [--block N]
  repeat ARCHIVE COUNT OUTPUT [--block N]
";

fn dispatch(args: Arguments, output: &mut impl Write) -> Result<i32> {
    let command = args.command();
    match command {
        "help" | "--help" | "-h" => {
            writeln!(output, "{HELP}")?;
            Ok(0)
        }
        "pack" | "ingest" => capture::pack_file(args, output),
        "unpack" => capture::unpack(args, output),
        "clip" => capture::clip(args, output),
        "repack" => capture::repack(args, output),
        "append" => capture::combine(args, output, false),
        "join" => capture::combine(args, output, true),
        "retime" | "shift" | "repeat" => capture::transform(args, output),
        "inspect" => inspect::inspect(args, output),
        "blocks" => inspect::blocks(args, output),
        "lanes" => inspect::lanes(args, output),
        "verify" => inspect::verify(args, output),
        "scan" => inspect::scan(args, output),
        "compare" => inspect::compare(args, output),
        "window" | "edges" | "weave" | "pulses" | "pulse" | "pulse-window" | "pulses-window"
        | "pulse-scan" | "pulse-reconstruct" | "pulse-recovery" | "reconstruct-pulses"
        | "reconstruct" | "recover-pulses" | "recover-pulse" | "find-pulses" | "scan-pulses"
        | "trigger" | "trigger-pulses" => query::window(args, output),
        "state" => query::state(args, output),
        "record" => operations::record(args, output),
        "coincidence" => operations::coincidence(args, output),
        "fingerprint" => operations::fingerprint(args, output),
        "gaps" => operations::gaps(args, output),
        "loss" => operations::loss(args, output),
        "stability" => operations::stability(args, output),
        "latency" => operations::latency(args, output),
        "hunks" => operations::hunks(args, output),
        "activity" => analytics::activity(args, output),
        "bus" => analytics::bus(args, output),
        "episodes" => analytics::episodes(args, output),
        "gate" => analytics::gate(args, output),
        "profile" => analytics::profile(args, output),
        _ => Err(Error::Usage(format!("unknown command {command:?}; use --help"))),
    }
}

pub fn execute(
    args: impl IntoIterator<Item = OsString>,
    output: &mut impl Write,
) -> Result<i32> {
    let args = Arguments::parse(args)?;
    let code = dispatch(args, output)?;
    output.flush()?;
    Ok(code)
}

pub fn run(args: impl IntoIterator<Item = OsString>) -> i32 {
    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());
    match execute(args, &mut out) {
        Ok(code) => code,
        Err(error) => {
            let _ = out.flush();
            eprintln!("{error}");
            error.exit_code()
        }
    }
}
