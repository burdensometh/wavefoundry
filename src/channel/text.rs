use super::{Capture, Clock, Lane, Run, Schema, Span, State, MAX_LANES, MAX_TEXT_RUNS};
use crate::{Error, Result};
use std::io::{BufRead, Write};

const MAX_LINE: usize = 1024;

pub(super) struct Input<R> {
    reader: R,
    bytes: Vec<u8>,
    line: usize,
}

impl<R: BufRead> Input<R> {
    pub(super) fn new(reader: R) -> Self {
        Self { reader, bytes: Vec::new(), line: 0 }
    }

    pub(super) fn next(&mut self) -> Result<Option<&str>> {
        loop {
            self.bytes.clear();
            loop {
                let available = self.reader.fill_buf()?;
                if available.is_empty() {
                    break;
                }
                let newline = available.iter().position(|&byte| byte == b'\n');
                let length = newline.map_or(available.len(), |index| index + 1);
                if length > MAX_LINE - self.bytes.len() {
                    return Err(Error::limit(format!("line {} is too long", self.line + 1)));
                }
                self.bytes.extend_from_slice(&available[..length]);
                self.reader.consume(length);
                if newline.is_some() {
                    break;
                }
            }
            if self.bytes.is_empty() {
                return Ok(None);
            }
            self.line += 1;

            let line = std::str::from_utf8(&self.bytes)
                .map_err(|_| Error::invalid(format!("invalid text at line {}", self.line)))?;
            let body = line.split('#').next().unwrap_or("").trim();
            if !body.is_empty() {
                break;
            }
        }

        Ok(Some(
            std::str::from_utf8(&self.bytes)
                .expect("validated above")
                .split('#')
                .next()
                .unwrap_or("")
                .trim(),
        ))
    }
}

fn integer(field: &str, value: Option<&str>) -> Result<u64> {
    value
        .ok_or_else(|| Error::invalid(format!("missing {field}")))?
        .parse()
        .map_err(|_| Error::invalid(format!("invalid integer for {field}")))
}

pub fn parse(reader: impl BufRead) -> Result<Capture> {
    let mut input = Input::new(reader);
    let header = input
        .next()?
        .ok_or_else(|| Error::invalid("capture text is empty"))?;
    let mut fields = header.split_whitespace();

    if fields.next() != Some("WFT1") {
        return Err(Error::invalid("expected a WFT1 capture header"));
    }

    let identity = fields
        .next()
        .ok_or_else(|| Error::invalid("missing capture identity"))?
        .to_owned();
    let clock = Clock::new(integer("clock", fields.next())?)?;
    let start = integer("start", fields.next())?;
    let end = integer("end", fields.next())?;
    if fields.next().is_some() {
        return Err(Error::invalid("extra field in capture header"));
    }

    let span = Span::new(start, end)?;
    let mut names: Vec<String> = Vec::new();
    let mut lanes: Vec<Lane> = Vec::new();
    let mut cursor = 0;
    let mut run_count = 0;

    while let Some(line) = input.next()? {
        let mut fields = line.split_whitespace();
        match fields.next() {
            Some("lane") => {
                if names.len() == MAX_LANES {
                    return Err(Error::limit("too many text lanes"));
                }
                if !lanes.last().map_or(true, |lane| lane.covers(span)) {
                    return Err(Error::invalid("previous lane ends before the capture"));
                }
                let name = fields
                    .next()
                    .ok_or_else(|| Error::invalid("missing lane name"))?;
                names.push(name.to_owned());
                lanes.push(Lane::empty());
                cursor = start;
            }
            Some("run") => {
                run_count += 1;
                if run_count > MAX_TEXT_RUNS {
                    return Err(Error::limit("input contains too many logical runs"));
                }
                let length = integer("run length", fields.next())?;
                let state: State = fields
                    .next()
                    .ok_or_else(|| Error::invalid("missing run state"))?
                    .parse()?;
                let run_span = Span::from_length(cursor, length)?;
                if !span.encloses(run_span) {
                    return Err(Error::invalid("run extends past capture end"));
                }
                lanes
                    .last_mut()
                    .ok_or_else(|| Error::invalid("declare a lane before its runs"))?
                    .push(Run::new(run_span, state))?;
                cursor = run_span.end();
            }
            _ => return Err(Error::invalid(format!("unrecognized capture line {line:?}"))),
        }

        if fields.next().is_some() {
            return Err(Error::invalid("extra field in lane declaration or run"));
        }
    }

    Capture::new(Schema::new(identity, clock, names)?, span, lanes)
}

pub fn write(mut writer: impl Write, capture: &Capture) -> Result<()> {
    let schema = capture.schema();
    let span = capture.span();

    writeln!(
        writer,
        "WFT1 {} {} {} {}",
        schema.identity(), schema.clock().hz(), span.start(), span.end()
    )?;

    for (name, lane) in schema.names().iter().zip(capture.lanes()) {
        writeln!(writer, "lane {name}")?;
        for run in lane.runs() {
            writeln!(writer, "run {} {}", run.span.len(), run.state)?;
        }
    }
    writer.flush()?;
    Ok(())
}
