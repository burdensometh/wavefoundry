use crate::encoder::{frame_length, read_header, Frame, Header, FRAME_FIXED};
use crate::channel::Span;
use crate::{Error, Result};
use std::fmt;
use std::io::{Read, Seek, SeekFrom};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PrefixIssue {
    MissingFrame { number: u32, byte: u64 },
    FrameHeader { number: u32, byte: u64 },
    PartialFrame { number: u32, byte: u64, available: u64, expected: usize },
    InvalidFrame { number: u32, byte: u64, reason: String },
    MissingDirectory { byte: u64, tail_bytes: u64 },
}

impl fmt::Display for PrefixIssue {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingFrame { number, byte } => write!(out, "missing-frame block={number} byte={byte}"),
            Self::FrameHeader { number, byte } => write!(out, "partial-header block={number} byte={byte}"),
            Self::PartialFrame { number, byte, available, expected } => write!(
                out, "partial-frame block={number} byte={byte} available={available} expected={expected}"
            ),
            Self::InvalidFrame { number, byte, reason } => {
                write!(out, "invalid-frame block={number} byte={byte} {reason}")
            }
            Self::MissingDirectory { byte, tail_bytes } => {
                write!(out, "unsealed-directory byte={byte} tail_bytes={tail_bytes}")
            }
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PrefixReport {
    pub header: Header,
    pub frames: u32,
    pub covered_end: u64,
    pub prefix_bytes: u64,
    pub issue: PrefixIssue,
}

/// One frame that was present, structurally parsed and fully verified while
/// scanning an interrupted original. Its absolute tick span is the grid span
/// declared by the capture header, so the recorded ranges stay on the original
/// clock and absolute coordinate system.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VerifiedBlock {
    pub number: u32,
    pub offset: u64,
    pub length: u32,
    pub span: Span,
}

impl VerifiedBlock {
    pub fn end_offset(self) -> u64 {
        self.offset + u64::from(self.length)
    }
}

/// The complete result of a raw scan of a possibly interrupted recording:
/// the intact capture header (which still remembers the planned end), every
/// contiguous verified frame from block zero, and the precise reason the
/// confirmed prefix stops.
#[derive(Clone, Debug)]
pub struct PrefixInventory {
    pub header: Header,
    pub blocks: Vec<VerifiedBlock>,
    /// Exclusive absolute tick end of the last verified frame; equals the
    /// header start when no frame was verified.
    pub verified_end: u64,
    /// Byte offset immediately after the last verified frame.
    pub prefix_bytes: u64,
    pub issue: PrefixIssue,
}

impl PrefixInventory {
    pub fn frame_count(&self) -> u32 {
        self.blocks.len() as u32
    }

    /// The contiguous verified absolute range `[header.start, verified_end)`,
    /// or `None` when the first frame is not complete.
    pub fn verified_span(&self) -> Option<Span> {
        Span::new(self.header.span().start(), self.verified_end).ok()
    }

    /// Planned grid blocks that were not reached by the verified prefix, each
    /// with the absolute tick segment the capture head originally assigned it.
    pub fn missing_blocks(&self) -> Vec<(u32, Span)> {
        let first = self.blocks.len() as u32;
        (first..self.header.block_count())
            .filter_map(|number| self.header.block_span(number).ok().map(|span| (number, span)))
            .collect()
    }

    /// Coalesced absolute tick segments still unverified inside the intended
    /// header range. Because the prefix is contiguous from block zero this is
    /// normally the single tail segment; the block list is retained for exact
    /// attribution.
    pub fn missing_ranges(&self) -> Vec<Span> {
        coalesce_spans(self.missing_blocks().into_iter().map(|(_, span)| span))
    }

    /// Coalesced missing segments that intersect `window`.
    pub fn missing_within(&self, window: Span) -> Vec<Span> {
        coalesce_spans(
            self.missing_blocks()
                .into_iter()
                .filter_map(|(_, span)| span.intersection(window)),
        )
    }

    /// The part of `window` already covered by verified frames.
    pub fn verified_part_of(&self, window: Span) -> Option<Span> {
        self.verified_span()?.intersection(window)
    }
}

/// Merge adjacent or overlapping half-open spans while preserving order.
pub fn coalesce_spans(spans: impl IntoIterator<Item = Span>) -> Vec<Span> {
    let mut sorted: Vec<Span> = spans.into_iter().collect();
    sorted.sort_by_key(|span| (span.start(), span.end()));
    let mut merged: Vec<Span> = Vec::new();
    for span in sorted {
        if let Some(last) = merged.last_mut() {
            if span.start() <= last.end() {
                if span.end() > last.end() {
                    // Span fields are private; rebuild through Span::new.
                    if let Ok(extended) = Span::new(last.start(), span.end()) {
                        *last = extended;
                    }
                }
                continue;
            }
        }
        merged.push(span);
    }
    merged
}

pub fn scan_prefix(mut reader: impl Read + Seek) -> Result<PrefixReport> {
    let inventory = scan_inventory(&mut reader)?;
    let frames = inventory.frame_count();
    Ok(PrefixReport {
        header: inventory.header,
        frames,
        covered_end: inventory.verified_end,
        prefix_bytes: inventory.prefix_bytes,
        issue: inventory.issue,
    })
}

/// Scan a raw WFV1 file without requiring a directory or trailer. Only
/// contiguous, fully verified frames starting at block zero are recorded; the
/// scan stops at the first unavailable or invalid frame and reports why.
pub fn scan_inventory<R: Read + Seek>(reader: &mut R) -> Result<PrefixInventory> {
    let length = reader.seek(SeekFrom::End(0))?;
    reader.seek(SeekFrom::Start(0))?;
    let (header, mut offset) = read_header(reader)?;
    let header_start = header.span().start();
    let mut verified_end = header_start;
    let mut blocks = Vec::new();

    let issue = loop {
        let available = length.saturating_sub(offset);
        let verified = blocks.len() as u32;
        if verified == header.block_count() {
            break PrefixIssue::MissingDirectory { byte: offset, tail_bytes: available };
        }
        if available == 0 {
            break PrefixIssue::MissingFrame { number: verified, byte: offset };
        }
        if available < FRAME_FIXED as u64 {
            break PrefixIssue::FrameHeader { number: verified, byte: offset };
        }

        let mut fixed = [0; FRAME_FIXED];
        reader.read_exact(&mut fixed)?;
        let frame_len = match frame_length(&fixed) {
            Ok(value) => value,
            Err(error) => break PrefixIssue::InvalidFrame {
                number: verified,
                byte: offset,
                reason: error.to_string(),
            },
        };
        if available < frame_len as u64 {
            break PrefixIssue::PartialFrame {
                number: verified,
                byte: offset,
                available,
                expected: frame_len,
            };
        }

        let mut bytes = vec![0; frame_len];
        bytes[..FRAME_FIXED].copy_from_slice(&fixed);
        reader.read_exact(&mut bytes[FRAME_FIXED..])?;
        let frame = match Frame::parse(bytes, verified, &header) {
            Ok(frame) => frame,
            Err(Error::Io(error)) => return Err(Error::Io(error)),
            Err(error) => {
                break PrefixIssue::InvalidFrame {
                    number: verified,
                    byte: offset,
                    reason: error.to_string(),
                }
            }
        };
        if let Err(error) = frame.verify() {
            break PrefixIssue::InvalidFrame {
                number: verified,
                byte: offset,
                reason: error.to_string(),
            };
        }

        let span = frame.span();
        verified_end = span.end();
        blocks.push(VerifiedBlock {
            number: verified,
            offset,
            length: frame_len as u32,
            span,
        });
        offset += frame_len as u64;
    };

    Ok(PrefixInventory {
        header,
        blocks,
        verified_end,
        prefix_bytes: offset,
        issue,
    })
}
