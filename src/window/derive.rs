use super::{fetch, LaneSelection};
use crate::channel::{projection, Capture, Clock, Lane, Schema, Span};
use crate::encoder::{pack, publish, PackOptions, PackReport, PublishMode, Seal};
use crate::index::{Archive, ReadWork};
use crate::{Error, Result};
use std::collections::HashSet;
use std::io::{Read, Seek};
use std::path::Path;

pub fn concatenate(first: &Capture, second: &Capture) -> Result<Capture> {
    if first.schema() != second.schema() {
        return Err(Error::conflict("append requires matching capture, clock and lane order"));
    }
    if first.span().end() != second.span().start() {
        return Err(Error::conflict(format!(
            "append requires adjacent spans; received {} and {}",
            first.span(), second.span()
        )));
    }

    let span = Span::new(first.span().start(), second.span().end())?;
    let mut lanes = first.lanes().to_vec();
    for (left, right) in lanes.iter_mut().zip(second.lanes()) {
        left.extend(right.runs().iter().copied())?;
    }
    Capture::new(first.schema().clone(), span, lanes)
}

pub fn join(first: &Capture, second: &Capture, identity: String) -> Result<Capture> {
    if first.schema().clock() != second.schema().clock() || first.span() != second.span() {
        return Err(Error::conflict("join requires the same clock and capture span"));
    }

    let mut seen: HashSet<&str> = first.schema().names().iter().map(String::as_str).collect();
    let mut names = first.schema().names().to_vec();
    for name in second.schema().names() {
        if !seen.insert(name.as_str()) {
            return Err(Error::conflict(format!("join lane name {name} is present in both captures")));
        }
        names.push(name.clone());
    }

    let schema = Schema::new(identity, first.schema().clock(), names)?;
    let mut lanes: Vec<Lane> = first.lanes().to_vec();
    lanes.extend_from_slice(second.lanes());
    Capture::new(schema, first.span(), lanes)
}

pub fn retime(capture: &Capture, new_clock: Clock) -> Result<Capture> {
    projection(capture, new_clock)
}

pub fn shift(capture: &Capture, ticks: i64) -> Result<Capture> {
    let span = capture.span().shifted(ticks)?;
    let lanes = capture
        .lanes()
        .iter()
        .map(|lane| lane.shifted(ticks))
        .collect::<Result<Vec<_>>>()?;
    Capture::new(capture.schema().clone(), span, lanes)
}

pub fn write_clip<R: Read + Seek>(
    archive: &mut Archive<R>,
    span: Span,
    selection: &LaneSelection,
    destination: &Path,
    block_ticks: u64,
) -> Result<(PackReport, ReadWork)> {
    let window = fetch(archive, span, selection)?;
    let options = PackOptions { block_ticks, seal: Seal::Complete };
    let packed = publish(destination, PublishMode::CreateNew, |out| {
        pack(out, &window.capture, options)
    })?;
    Ok((packed, window.work))
}
