use super::args::Arguments;
use super::report;
use crate::channel::{self, Capture, Clock};
use crate::encoder::{pack, publish, PackOptions, PackReport, PublishMode, Seal};
use crate::index::Archive;
use crate::window::{self, LaneSelection};
use crate::Result;
use std::fs::File;
use std::io::{BufReader, Write};
use std::path::Path;

fn mode(args: &Arguments) -> PublishMode {
    if args.flag("replace") {
        PublishMode::Replace
    } else {
        PublishMode::CreateNew
    }
}

fn save(
    capture: &Capture,
    path: &Path,
    options: PackOptions,
    mode: PublishMode,
) -> Result<PackReport> {
    publish(path, mode, |out| pack(out, capture, options))
}

fn load(path: &Path, selection: &LaneSelection) -> Result<(Capture, u64)> {
    let mut archive = Archive::open(path)?;
    let span = archive.header().span();
    let block = archive.header().block_ticks();
    let window = window::fetch(&mut archive, span, selection)?;
    Ok((window.capture, block))
}

pub(super) fn pack_file(args: Arguments, output: &mut impl Write) -> Result<i32> {
    args.expect(2, &["block", "prefix", "replace"])?;
    let in_file = BufReader::new(File::open(args.path(0))?);
    let capture = if args.command() == "ingest" {
        channel::EventInput::open(in_file)?.read_capture()?
    } else {
        channel::parse(in_file)?
    };
    let options = PackOptions {
        block_ticks: args.block_ticks(None)?,
        seal: args.option_number("prefix")?.map_or(Seal::Complete, |blocks| Seal::Prefix { blocks }),
    };
    let saved = save(&capture, args.path(1), options, mode(&args))?;
    report::pack(output, saved)?;
    Ok(0)
}

pub(super) fn unpack(args: Arguments, output: &mut impl Write) -> Result<i32> {
    args.expect(1, &["lanes"])?;
    let (capture, _) = load(args.path(0), &args.lane_selection()?)?;
    channel::write(output, &capture)?;
    Ok(0)
}

pub(super) fn clip(args: Arguments, output: &mut impl Write) -> Result<i32> {
    args.expect(4, &["block", "lanes"])?;
    let mut archive = Archive::open(args.path(0))?;
    let ticks = args.block_ticks(Some(archive.header().block_ticks()))?;
    let (saved, work) = window::write_clip(
        &mut archive,
        args.span(1)?,
        &args.lane_selection()?,
        args.path(3),
        ticks,
    )?;
    report::pack(&mut *output, saved)?;
    report::work(output, work)?;
    Ok(0)
}

pub(super) fn repack(args: Arguments, output: &mut impl Write) -> Result<i32> {
    args.expect(2, &["block", "replace"])?;
    let (capture, block) = load(args.path(0), &LaneSelection::All)?;
    let options = PackOptions { block_ticks: args.block_ticks(Some(block))?, seal: Seal::Complete };
    report::pack(output, save(&capture, args.path(1), options, mode(&args))?)?;
    Ok(0)
}

pub(super) fn combine(args: Arguments, output: &mut impl Write, join: bool) -> Result<i32> {
    args.expect(if join { 4 } else { 3 }, &["block"])?;
    let (left, block) = load(args.path(0), &LaneSelection::All)?;
    let (right, _) = load(args.path(1), &LaneSelection::All)?;
    let capture = if join {
        window::join(&left, &right, args.text(3, "identity")?.to_owned())?
    } else {
        window::concatenate(&left, &right)?
    };
    let options = PackOptions { block_ticks: args.block_ticks(Some(block))?, seal: Seal::Complete };
    let saved = save(&capture, args.path(2), options, PublishMode::CreateNew)?;
    report::pack(output, saved)?;
    Ok(0)
}

pub(super) fn transform(args: Arguments, output: &mut impl Write) -> Result<i32> {
    args.expect(3, &["block"])?;
    let (source, block) = load(args.path(0), &LaneSelection::All)?;
    let result = match args.command() {
        "retime" => window::retime(&source, Clock::new(args.number(1, "clock rate")?)?)?,
        "repeat" => channel::repeat(&source, args.number(1, "repeat count")?)?,
        "shift" => window::shift(&source, args.number(1, "tick offset")?)?,
        _ => unreachable!("dispatch selects a capture transform"),
    };
    let options = PackOptions { block_ticks: args.block_ticks(Some(block))?, seal: Seal::Complete };
    let saved = save(&result, args.path(2), options, PublishMode::CreateNew)?;
    report::pack(output, saved)?;
    Ok(0)
}
