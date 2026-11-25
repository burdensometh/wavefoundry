use super::frame::write_frame;
use super::{Header, PackReport};
use crate::channel::Capture;
use crate::index::{encode_directory, BlockEntry};
use crate::{Error, Result};
use std::io::Write;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Progress {
    Open,
    Poisoned,
}

/// Incremental writer for an acquisition device that supplies one complete
/// logical frame at a time. The file becomes queryable when its directory is
/// published. Until then the frame boundaries are available to prefix audit.
pub struct FrameWriter<W> {
    output: W,
    header: Header,
    offset: u64,
    entries: Vec<BlockEntry>,
    progress: Progress,
}

impl<W: Write> FrameWriter<W> {
    pub fn begin(mut output: W, header: Header) -> Result<Self> {
        let bytes = header.encode()?;
        output.write_all(&bytes)?;
        Ok(Self {
            offset: bytes.len() as u64,
            output,
            header,
            entries: Vec::new(),
            progress: Progress::Open,
        })
    }

    pub fn header(&self) -> &Header {
        &self.header
    }

    pub(super) fn get_ref(&self) -> &W {
        &self.output
    }

    pub fn blocks(&self) -> u32 {
        self.entries.len() as u32
    }

    pub fn report(&self) -> PackReport {
        self.snapshot(false)
    }

    fn require_open(&self) -> Result<()> {
        if self.progress != Progress::Open {
            return Err(Error::conflict("writer stopped after an incomplete write"));
        }
        Ok(())
    }

    fn snapshot(&self, sealed: bool) -> PackReport {
        PackReport {
            bytes: self.offset,
            blocks: self.blocks(),
            sealed,
            covered_end: self
                .entries
                .last()
                .map_or(self.header.span().start(), |entry| entry.span().end()),
        }
    }

    fn checked_write(&mut self, bytes: &[u8]) -> Result<()> {
        let next = self
            .offset
            .checked_add(bytes.len() as u64)
            .ok_or_else(|| Error::limit("archive byte position exceeds u64"))?;
        if let Err(error) = self.output.write_all(bytes) {
            self.progress = Progress::Poisoned;
            return Err(error.into());
        }
        self.offset = next;
        Ok(())
    }

    pub fn push_capture(&mut self, capture: &Capture) -> Result<BlockEntry> {
        self.require_open()?;
        let number = self.blocks();
        let span = self.header.block_span(number)?;
        if capture.span() != span {
            return Err(Error::invalid(format!("expected fragment {span}; found {}", capture.span())));
        }
        self.write_capture(capture)
    }

    pub(super) fn write_capture(&mut self, capture: &Capture) -> Result<BlockEntry> {
        self.require_open()?;
        if capture.schema() != self.header.schema() {
            return Err(Error::conflict("fragment schema differs from the acquisition header"));
        }
        let number = self.blocks();
        let span = self.header.block_span(number)?;
        let frame = write_frame(&self.header, capture, number)?;
        let entry = BlockEntry::new(number, span, self.offset, frame.len() as u32);
        self.checked_write(&frame)?;
        self.entries.push(entry);
        Ok(entry)
    }

    pub fn drain(&mut self) -> Result<PackReport> {
        self.require_open()?;
        if let Err(error) = self.output.flush() {
            self.progress = Progress::Poisoned;
            return Err(error.into());
        }
        Ok(self.report())
    }

    pub fn seal(mut self) -> Result<(W, PackReport)> {
        self.require_open()?;
        if self.blocks() != self.header.block_count() {
            return Err(Error::conflict(format!(
                "cannot seal at block {}; expected {}",
                self.blocks(), self.header.block_count()
            )));
        }
        let directory = encode_directory(&self.entries, self.offset)?;
        self.checked_write(&directory)?;
        self.output.flush()?;
        let report = self.snapshot(true);
        Ok((self.output, report))
    }

    pub fn stop(mut self) -> Result<(W, PackReport)> {
        self.drain()?;
        let report = self.snapshot(false);
        Ok((self.output, report))
    }
}
