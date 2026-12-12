use crate::bitstream::wire::{
    append_crc, append_u32, append_u64, checked_payload, Wire,
};
use crate::channel::Span;
use crate::encoder::{Header, FRAME_FIXED, MAX_FRAME_BYTES};
use crate::{Error, Result};
use std::io::{Read, Seek, SeekFrom};

pub const MAX_BLOCKS: u32 = 1_000_000;
const DIRECTORY_MARK: &[u8; 4] = b"WFD1";
const TRAILER_MARK: &[u8; 4] = b"WFE1";
const DIRECTORY_OVERHEAD: u64 = 12;
const BLOCK_ENTRY_BYTES: u64 = 28;
const TRAILER_BYTES: u64 = 16;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BlockEntry {
    number: u32,
    span: Span,
    offset: u64,
    length: u32,
}

impl BlockEntry {
    pub(crate) fn new(number: u32, span: Span, offset: u64, length: u32) -> Self {
        Self { number, span, offset, length }
    }

    pub fn number(self) -> u32 {
        self.number
    }

    pub fn span(self) -> Span {
        self.span
    }

    pub fn offset(self) -> u64 {
        self.offset
    }

    pub fn length(self) -> u32 {
        self.length
    }

    pub fn end_offset(self) -> Result<u64> {
        self.offset
            .checked_add(u64::from(self.length))
            .ok_or_else(|| Error::format("block byte offset overflows"))
    }
}

fn directory_bytes(blocks: u32) -> u64 {
    DIRECTORY_OVERHEAD + BLOCK_ENTRY_BYTES * u64::from(blocks)
}

pub(crate) fn encode_directory(entries: &[BlockEntry], start: u64) -> Result<Vec<u8>> {
    let count = u32::try_from(entries.len()).map_err(|_| Error::limit("directory entry overflow"))?;
    if count == 0 || count > MAX_BLOCKS {
        return Err(Error::limit("directory block count outside WFV1 range"));
    }

    let expected = directory_bytes(count);
    let mut bytes = Vec::with_capacity((expected + TRAILER_BYTES) as usize);
    bytes.extend_from_slice(DIRECTORY_MARK);
    append_u32(&mut bytes, count);
    for entry in entries {
        append_u64(&mut bytes, entry.offset);
        append_u32(&mut bytes, entry.length);
        append_u64(&mut bytes, entry.span.start());
        append_u64(&mut bytes, entry.span.end());
    }
    append_crc(&mut bytes);
    let trailer_start = bytes.len();
    bytes.extend_from_slice(TRAILER_MARK);
    append_u64(&mut bytes, start);
    let checksum = crate::bitstream::crc32(&bytes[trailer_start..]);
    append_u32(&mut bytes, checksum);
    Ok(bytes)
}

pub(super) fn read_directory(
    reader: &mut (impl Read + Seek),
    header: &Header,
    first_frame: u64,
    file_len: u64,
) -> Result<Vec<BlockEntry>> {
    let expected = directory_bytes(header.block_count());
    let trailer_start = file_len
        .checked_sub(TRAILER_BYTES)
        .filter(|&start| start >= first_frame + expected)
        .ok_or_else(|| Error::format("capture has no sealed directory"))?;

    reader.seek(SeekFrom::Start(trailer_start))?;
    let mut trailer = [0; TRAILER_BYTES as usize];
    reader.read_exact(&mut trailer)?;
    if &trailer[..4] != TRAILER_MARK {
        return Err(Error::format("capture has no sealed directory"));
    }
    let mut marker = Wire::new(checked_payload(&trailer, "directory trailer")?);
    marker.expect(TRAILER_MARK, "directory trailer")?;
    let start = marker.u64()?;
    marker.finish("directory trailer")?;
    if start < first_frame || trailer_start.checked_sub(start) != Some(expected) {
        return Err(Error::format("directory location contradicts header and file length"));
    }

    reader.seek(SeekFrom::Start(start))?;
    let mut bytes = vec![0; expected as usize];
    reader.read_exact(&mut bytes)?;
    let mut wire = Wire::new(checked_payload(&bytes, "directory")?);
    wire.expect(DIRECTORY_MARK, "directory")?;
    let count = wire.u32()?;
    if count != header.block_count() {
        return Err(Error::format("directory block count contradicts header"));
    }

    let mut entries = Vec::with_capacity(count as usize);
    let mut next = first_frame;
    for index in 0..count {
        let offset = wire.u64()?;
        let length = wire.u32()?;
        let span = header.block_span(index)?;
        let span_start = wire.u64()?;
        let span_end = wire.u64()?;
        if offset != next || !(FRAME_FIXED..=MAX_FRAME_BYTES).contains(&(length as usize)) {
            return Err(Error::format(format!("directory frame {index} has an invalid byte range")));
        }
        if span.start() != span_start || span.end() != span_end {
            return Err(Error::format(format!("directory frame {index} has an invalid time range")));
        }
        let entry = BlockEntry::new(index, span, offset, length);
        next = entry.end_offset()?;
        if next > start {
            return Err(Error::format(format!("directory frame {index} overlaps directory bytes")));
        }
        entries.push(entry);
    }
    if next != start {
        return Err(Error::format("gap before capture directory"));
    }
    wire.finish("directory")?;
    Ok(entries)
}
