use crate::encoder::{frame_length, read_header, Frame, Header, FRAME_FIXED};
use crate::{Error, Result};
use std::fmt;
use std::io::{Read, Seek, SeekFrom};

#[derive(Debug, Eq, PartialEq)]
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

#[derive(Debug)]
pub struct PrefixReport {
    pub header: Header,
    pub frames: u32,
    pub covered_end: u64,
    pub prefix_bytes: u64,
    pub issue: PrefixIssue,
}

pub fn scan_prefix(mut reader: impl Read + Seek) -> Result<PrefixReport> {
    let length = reader.seek(SeekFrom::End(0))?;
    reader.seek(SeekFrom::Start(0))?;
    let (header, mut offset) = read_header(&mut reader)?;
    let mut verified = 0;
    let mut covered_end = header.span().start();

    let issue = loop {
        let available = length.saturating_sub(offset);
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
        let checked = Frame::parse(bytes, verified, &header).and_then(|frame| {
            frame.verify()?;
            Ok(frame.span().end())
        });

        match checked {
            Ok(end) => covered_end = end,
            Err(Error::Io(error)) => return Err(Error::Io(error)),
            Err(error) => break PrefixIssue::InvalidFrame {
                number: verified,
                byte: offset,
                reason: error.to_string(),
            },
        }
        verified += 1;
        offset += frame_len as u64;
    };

    Ok(PrefixReport { header, frames: verified, covered_end, prefix_bytes: offset, issue })
}
