use super::args::Arguments;
use super::report;
use crate::handoff::{fetch_prefix_inventory, handoff_archive};
use crate::index::{scan_inventory, Archive, PrefixInventory};
use crate::encoder::{PackReport, PublishMode};
use crate::window::fetch;
use crate::Result;
use std::fs::File;
use std::io::{BufReader, Write};
use std::path::PathBuf;

/// Format a sorted list of block numbers as compact ranges, e.g. `2`,
/// `2..3`, or `0..2,4`.
fn block_list(numbers: &[u32]) -> String {
    if numbers.is_empty() {
        return String::new();
    }
    let mut parts = Vec::new();
    let mut start = numbers[0];
    let mut previous = numbers[0];
    for &number in &numbers[1..] {
        if number == previous + 1 {
            previous = number;
            continue;
        }
        parts.push(if start == previous {
            start.to_string()
        } else {
            format!("{start}..{previous}")
        });
        start = number;
        previous = number;
    }
    parts.push(if start == previous {
        start.to_string()
    } else {
        format!("{start}..{previous}")
    });
    parts.join(",")
}

fn write_missing(mut output: impl Write, missing: &[crate::channel::Span]) -> Result<()> {
    for span in missing {
        writeln!(output, "missing span={span}")?;
    }
    Ok(())
}

fn print_inventory_summary(
    output: &mut impl Write,
    path: &std::path::Path,
    inventory: &PrefixInventory,
) -> Result<()> {
    match inventory.verified_span() {
        Some(span) => {
            writeln!(
                output,
                "prefix source={} sealed=false frames={} verified={span} intended={} prefix_bytes={} issue={}",
                path.display(),
                inventory.frame_count(),
                inventory.header.span(),
                inventory.prefix_bytes,
                inventory.issue
            )?;
        }
        None => {
            writeln!(
                output,
                "prefix source={} sealed=false frames=0 verified=- intended={} prefix_bytes={} issue={}",
                path.display(),
                inventory.header.span(),
                inventory.prefix_bytes,
                inventory.issue
            )?;
        }
    }
    Ok(())
}

/// `prefix ARCHIVE [START END] [--lanes A,B]`
///
/// Queries the verified absolute beat ranges directly from a (possibly
/// interrupted) original. Without a window it lists every contiguous verified
/// frame and the planned segments that are still missing. With a window it
/// decodes the verified frames inside the window and explicitly reports the
/// missing intersections.
pub(super) fn prefix(args: Arguments, output: &mut impl Write) -> Result<i32> {
    let count = args.positional_count();
    if count != 1 && count != 3 {
        return Err(crate::Error::Usage(format!(
            "{} expects ARCHIVE or ARCHIVE START END; use --help",
            args.command()
        )));
    }
    args.expect(count, &["lanes"])?;
    let path = args.path(0);
    let window = if count == 3 { Some(args.span(1)?) } else { None };
    let selection = args.lane_selection()?;

    // A fully sealed archive serves through the ordinary directory path.
    if let Ok(mut archive) = Archive::open(path) {
        let header = archive.header();
        writeln!(
            output,
            "prefix source={} sealed=true frames={} verified={} intended={} bytes={}",
            path.display(),
            header.block_count(),
            header.span(),
            header.span(),
            archive.len_bytes()
        )?;
        if let Some(span) = window {
            let result = fetch(&mut archive, span, &selection)?;
            report::window(&mut *output, &result.capture)?;
            report::work(output, result.work)?;
            return Ok(0);
        }
        for entry in archive.entries() {
            writeln!(
                output,
                "verified block id={} span={} byte={} length={}",
                entry.number(),
                entry.span(),
                entry.offset(),
                entry.length()
            )?;
        }
        return Ok(0);
    }

    // Interrupted or unsealed original: raw contiguous-prefix scan. The
    // original is opened read-only and never touched.
    let mut reader = BufReader::new(File::open(path)?);
    let inventory = scan_inventory(&mut reader)?;
    print_inventory_summary(output, path, &inventory)?;

    let Some(span) = window else {
        for block in &inventory.blocks {
            writeln!(
                output,
                "verified block id={} span={} source_byte={} length={}",
                block.number, block.span, block.offset, block.length
            )?;
        }
        let missing_blocks = inventory.missing_blocks();
        if !missing_blocks.is_empty() {
            let numbers: Vec<u32> = missing_blocks.iter().map(|(number, _)| *number).collect();
            for range in inventory.missing_ranges() {
                writeln!(
                    output,
                    "missing span={range} blocks={}",
                    block_list(&numbers)
                )?;
            }
        }
        // Same exit convention as `scan`: a valid unsealed prefix report is 7.
        return Ok(7);
    };

    let result = fetch_prefix_inventory(&inventory, &mut reader, span, &selection)?;
    writeln!(
        output,
        "coverage requested={} verified={}",
        span,
        result.verified.map_or_else(|| "-".to_owned(), |value| value.to_string())
    )?;
    if let Some(capture) = &result.capture {
        report::window(&mut *output, capture)?;
    } else {
        writeln!(output, "no verified ticks inside requested window")?;
    }
    write_missing(&mut *output, &result.missing)?;
    report::work(output, result.work)?;
    Ok(7)
}

/// Default delivery path for a one-argument handoff invocation:
/// `<original-stem>.handoff.wfv` beside the original.
fn default_output(source: &std::path::Path) -> PathBuf {
    let file = source
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("recording.wfv");
    let stem = file.strip_suffix(".wfv").unwrap_or(file);
    let parent = source
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    parent.join(format!("{stem}.handoff.wfv"))
}

/// `handoff ORIGINAL [OUTPUT] [--replace]`
///
/// Publishes a standard reopenable sealed archive containing only the frames
/// that are complete and contiguous from block zero. Refuses (without writing
/// the destination) when the first frame is incomplete. The original file is
/// only ever opened read-only.
pub(super) fn deliver(args: Arguments, output: &mut impl Write) -> Result<i32> {
    let count = args.positional_count();
    if count != 1 && count != 2 {
        return Err(crate::Error::Usage(format!(
            "{} expects ORIGINAL [OUTPUT]; use --help",
            args.command()
        )));
    }
    args.expect(count, &["replace"])?;
    let source = args.path(0);
    let default_path;
    let destination = if count == 2 {
        args.path(1)
    } else {
        default_path = default_output(source);
        &default_path
    };
    let mode = if args.flag("replace") {
        PublishMode::Replace
    } else {
        PublishMode::CreateNew
    };

    let report = handoff_archive(source, destination, mode)?;
    writeln!(
        output,
        "handoff source={} output={} frames={} verified={} intended={} output_bytes={} source_bytes={} issue={}",
        report.source.display(),
        report.output.display(),
        report.frames,
        report.verified_span,
        report.intended_span,
        report.output_bytes,
        report.source_bytes,
        report.issue
    )?;
    for block in &report.blocks {
        writeln!(
            output,
            "delivered block id={} span={} source_byte={} length={}",
            block.number, block.span, block.offset, block.length
        )?;
    }
    write_missing(&mut *output, &report.missing)?;
    report::pack(
        output,
        PackReport {
            bytes: report.output_bytes,
            blocks: report.frames,
            sealed: true,
            covered_end: report.verified_span.end(),
        },
    )?;
    Ok(0)
}

/// `recover` is the operator-facing entry point that dispatches on arity:
/// `recover ORIGINAL` / `recover ORIGINAL START END` query the verified
/// prefix, while `recover ORIGINAL OUTPUT` performs the sealed handoff.
pub(super) fn recover(args: Arguments, output: &mut impl Write) -> Result<i32> {
    match args.positional_count() {
        2 => deliver(args, output),
        1 | 3 => prefix(args, output),
        count => Err(crate::Error::Usage(format!(
            "recover expects ORIGINAL, ORIGINAL START END, or ORIGINAL OUTPUT (got {count} positional arguments); use --help"
        ))),
    }
}
