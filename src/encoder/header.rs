use crate::bitstream::wire::{
    append_crc, append_label, append_u16, append_u32, append_u64, checked_payload, Wire,
};
use crate::channel::{Clock, Schema, Span, MAX_LANES};
use crate::{Error, Result};
use std::io::Read;

const MARK: &[u8; 4] = b"WFV1";
const FIXED: usize = 8;
const MIN_HEADER: usize = 44;
const MAX_HEADER: usize = 16 * 1024;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Header {
    schema: Schema,
    span: Span,
    block_ticks: u64,
}

impl Header {
    pub fn new(schema: Schema, span: Span, block_ticks: u64) -> Result<Self> {
        if block_ticks == 0 || block_ticks > crate::channel::MAX_TICK {
            return Err(Error::invalid("block ticks must be positive and fit in 63 bits"));
        }
        let block_count = span.len().div_ceil(block_ticks);
        if block_count > u64::from(crate::index::MAX_BLOCKS) {
            return Err(Error::limit(format!("capture would contain {block_count} blocks")));
        }
        Ok(Self { schema, span, block_ticks })
    }

    pub fn schema(&self) -> &Schema {
        &self.schema
    }

    pub fn span(&self) -> Span {
        self.span
    }

    pub fn block_ticks(&self) -> u64 {
        self.block_ticks
    }

    pub fn block_count(&self) -> u32 {
        self.span.len().div_ceil(self.block_ticks) as u32
    }

    pub fn block_span(&self, block: u32) -> Result<Span> {
        if block >= self.block_count() {
            return Err(Error::invalid(format!("block {block} is outside the capture")));
        }
        let start = self.span.start() + u64::from(block) * self.block_ticks;
        let length = self.block_ticks.min(self.span.end() - start);
        Span::from_length(start, length)
    }

    pub fn block_at(&self, tick: u64) -> Option<u32> {
        if !self.span.contains(tick) {
            return None;
        }
        Some(((tick - self.span.start()) / self.block_ticks) as u32)
    }

    pub(crate) fn encode(&self) -> Result<Vec<u8>> {
        let mut bytes = MARK.to_vec();
        append_u32(&mut bytes, 0);
        append_u64(&mut bytes, self.span.start());
        append_u64(&mut bytes, self.span.end());
        append_u64(&mut bytes, self.block_ticks);
        append_u64(&mut bytes, self.schema.clock().hz());
        append_u16(&mut bytes, self.schema.names().len() as u16);
        append_label(&mut bytes, self.schema.identity())?;
        for name in self.schema.names() {
            append_label(&mut bytes, name)?;
        }

        let length = (bytes.len() + 4) as u32;
        bytes[4..FIXED].copy_from_slice(&length.to_le_bytes());
        append_crc(&mut bytes);
        Ok(bytes)
    }

    fn decode(bytes: &[u8]) -> Result<Self> {
        let mut wire = Wire::new(checked_payload(bytes, "capture header")?);
        wire.expect(MARK, "capture header")?;
        if wire.u32()? as usize != bytes.len() {
            return Err(Error::format("capture header length mismatch"));
        }
        let start = wire.u64()?;
        let end = wire.u64()?;
        let block_ticks = wire.u64()?;
        let clock = Clock::new(wire.u64()?).map_err(|error| Error::format(error.to_string()))?;
        let count = usize::from(wire.u16()?);
        if !(1..=MAX_LANES).contains(&count) {
            return Err(Error::format("capture header lane count outside supported range"));
        }
        let identity = wire.label()?;
        let mut lanes = Vec::with_capacity(count);
        for _ in 0..count {
            lanes.push(wire.label()?);
        }
        wire.finish("capture header")?;

        let span = Span::new(start, end).map_err(|error| Error::format(error.to_string()))?;
        let schema = Schema::new(identity, clock, lanes)
            .map_err(|error| Error::format(error.to_string()))?;
        Self::new(schema, span, block_ticks).map_err(|error| Error::format(error.to_string()))
    }
}

pub(crate) fn read_header(reader: &mut impl Read) -> Result<(Header, u64)> {
    let mut fixed = [0; FIXED];
    reader
        .read_exact(&mut fixed)
        .map_err(|error| truncated(error, "capture header prefix"))?;
    let mut wire = Wire::new(&fixed);
    wire.expect(MARK, "capture header")?;
    let length = wire.u32()? as usize;
    if !(MIN_HEADER..=MAX_HEADER).contains(&length) {
        return Err(Error::format("capture header length outside supported range"));
    }

    let mut bytes = vec![0; length];
    bytes[..FIXED].copy_from_slice(&fixed);
    reader
        .read_exact(&mut bytes[FIXED..])
        .map_err(|error| truncated(error, "capture header"))?;
    let header = Header::decode(&bytes)?;
    Ok((header, length as u64))
}

pub(super) fn truncated(error: std::io::Error, section: &str) -> Error {
    if error.kind() == std::io::ErrorKind::UnexpectedEof {
        return Error::format(format!("truncated {section}"));
    }
    Error::Io(error)
}
