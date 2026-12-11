use super::Header;
use crate::bitstream::wire::{
    append_crc, append_u32, append_u64, checked_payload, split_checksum, Wire,
};
use crate::bitstream::{crc32, decode, encode, DecodedLane, RunCursor};
use crate::channel::{Capture, Span};
use crate::{Error, Result};
use std::ops::Range;

const FRAME_MARK: &[u8; 4] = b"WFB1";
pub(crate) const FRAME_FIXED: usize = 8;
pub(crate) const MAX_FRAME_BYTES: usize = 32 * 1024 * 1024;
const TABLE_ENTRY: usize = 12;
const FRAME_HEADER: usize = 28;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FrameLane {
    pub bit_len: u32,
    pub run_count: u32,
    pub checksum: u32,
    bytes: Range<usize>,
}

impl FrameLane {
    pub fn range(&self) -> Range<usize> {
        self.bytes.clone()
    }
}

#[derive(Debug)]
pub struct DecodedFrame {
    pub lanes: Vec<(usize, DecodedLane)>,
    pub payload_bytes: u64,
}

#[derive(Debug)]
pub struct Frame {
    number: u32,
    span: Span,
    bytes: Vec<u8>,
    lanes: Vec<FrameLane>,
}

pub(crate) fn frame_length(fixed: &[u8]) -> Result<usize> {
    let mut wire = Wire::new(fixed);
    wire.expect(FRAME_MARK, "frame")?;
    let length = wire.u32()? as usize;
    if !(FRAME_HEADER + TABLE_ENTRY + 5..=MAX_FRAME_BYTES).contains(&length) {
        return Err(Error::format("frame length outside supported range"));
    }
    Ok(length)
}

pub(super) fn write_frame(header: &Header, capture: &Capture, number: u32) -> Result<Vec<u8>> {
    let span = header.block_span(number)?;
    let mut bytes = FRAME_MARK.to_vec();
    append_u32(&mut bytes, 0);
    append_u32(&mut bytes, number);
    append_u64(&mut bytes, span.start());
    append_u64(&mut bytes, span.end());
    let mut payloads = Vec::with_capacity(capture.lanes().len());
    let mut payload_len = 0;

    for lane in capture.lanes() {
        let encoded = encode(&lane.slice(span)?, span)?;
        append_u32(&mut bytes, encoded.bits.bits);
        append_u32(&mut bytes, encoded.run_count);
        append_u32(&mut bytes, crc32(&encoded.bits.bytes));
        payload_len += encoded.bits.bytes.len();
        if FRAME_HEADER + TABLE_ENTRY * capture.lanes().len() + payload_len + 4 > MAX_FRAME_BYTES {
            return Err(Error::limit(format!("frame {number} exceeds encoded byte budget")));
        }
        payloads.push(encoded.bits.bytes);
    }

    for payload in payloads {
        bytes.extend_from_slice(&payload);
    }
    let length = (bytes.len() + 4) as u32;
    bytes[4..FRAME_FIXED].copy_from_slice(&length.to_le_bytes());
    append_crc(&mut bytes);
    Ok(bytes)
}

impl Frame {
    /// Parses the frame structure: marker, declared size, block identity,
    /// endpoint range, and the per-lane table and payload windows.
    ///
    /// The closing frame CRC is deliberately *not* enforced here. A damaged
    /// payload of one lane invalidates the frame-wide CRC while every other
    /// lane may still be intact; callers that only read selected lanes rely on
    /// [`Frame::decode_lane`] to authenticate each selected payload with its
    /// own CRC and exact bitstream decode. Whole-frame trust is enforced by
    /// [`Frame::check_frame_checksum`] and [`Frame::verify`].
    pub fn parse(bytes: Vec<u8>, expected: u32, header: &Header) -> Result<Self> {
        let (payload, _frame_crc) = split_checksum(&bytes, &format!("frame {expected}"))?;
        let mut wire = Wire::new(payload);
        wire.expect(FRAME_MARK, "frame")?;
        let length = wire.u32()? as usize;
        if length != bytes.len() || length > MAX_FRAME_BYTES {
            return Err(Error::format(format!("frame {expected} length mismatch")));
        }

        let number = wire.u32()?;
        let start = wire.u64()?;
        let end = wire.u64()?;
        let span = header.block_span(expected)?;
        if number != expected || start != span.start() || end != span.end() {
            return Err(Error::format(format!(
                "frame {expected} identity or span mismatch ({number} at {start}..{end})"
            )));
        }

        let mut lanes = Vec::with_capacity(header.schema().names().len());
        let mut offset = FRAME_HEADER + TABLE_ENTRY * header.schema().names().len();
        for lane in 0..header.schema().names().len() {
            let bit_len = wire.u32()?;
            let run_count = wire.u32()?;
            let checksum = wire.u32()?;
            if run_count == 0 || u64::from(run_count) > span.len() || bit_len == 0 {
                return Err(Error::format(format!("invalid frame {expected} lane {lane} declaration")));
            }
            let next = offset + bit_len.div_ceil(8) as usize;
            if next > payload.len() {
                return Err(Error::format(format!("frame {expected} lane {lane} crosses end of frame")));
            }
            lanes.push(FrameLane { bit_len, run_count, checksum, bytes: offset..next });
            offset = next;
        }
        if offset != payload.len() {
            return Err(Error::format(format!("unexpected bytes at end of frame {expected}")));
        }

        for lane in &lanes {
            wire.take(lane.bytes.len())?;
        }
        wire.finish("frame")?;
        Ok(Self { number, span, bytes, lanes })
    }

    pub fn number(&self) -> u32 {
        self.number
    }

    pub fn span(&self) -> Span {
        self.span
    }

    pub fn lanes(&self) -> &[FrameLane] {
        &self.lanes
    }

    pub fn byte_len(&self) -> usize {
        self.bytes.len()
    }

    fn lane_payload(&self, lane: usize) -> Result<(&FrameLane, &[u8])> {
        let meta = self.lanes.get(lane).ok_or_else(|| Error::invalid("lane index outside frame"))?;
        let bytes = &self.bytes[meta.bytes.clone()];
        if crc32(bytes) != meta.checksum {
            return Err(Error::format(format!(
                "frame {} lane {lane} payload checksum mismatch",
                self.number
            )));
        }
        Ok((meta, bytes))
    }

    pub fn cursor(&self, lane: usize) -> Result<RunCursor<'_>> {
        let (meta, bytes) = self.lane_payload(lane)?;
        RunCursor::new(bytes, meta.bit_len, meta.run_count, self.span)
    }

    pub fn decode_lane(&self, lane: usize) -> Result<DecodedLane> {
        let (meta, bytes) = self.lane_payload(lane)?;
        decode(bytes, meta.bit_len, meta.run_count, self.span).map_err(|error| {
            Error::format(format!(
                "frame {} lane {lane} bitstream failed: {error}",
                self.number
            ))
        })
    }

    pub fn decode_selected(&self, lanes: &[usize]) -> Result<DecodedFrame> {
        let mut payload_bytes = 0;
        let mut decoded = Vec::with_capacity(lanes.len());
        for &index in lanes {
            let lane = self.decode_lane(index)?;
            payload_bytes += self.lanes[index].bytes.len() as u64;
            decoded.push((index, lane));
        }
        Ok(DecodedFrame { lanes: decoded, payload_bytes })
    }

    /// Verifies the frame-wide CRC over every structural field, the lane
    /// table, and all payloads except the closing CRC itself.
    pub fn check_frame_checksum(&self) -> Result<()> {
        checked_payload(&self.bytes, &format!("frame {}", self.number))?;
        Ok(())
    }

    /// Strict whole-frame verification: the frame CRC, every lane payload CRC,
    /// and every bitstream decoded through its final run.
    pub fn verify(&self) -> Result<()> {
        self.check_frame_checksum()?;
        for lane in 0..self.lanes.len() {
            let mut cursor = self.cursor(lane)?;
            while cursor.next_run()?.is_some() {}
            cursor.finish()?;
        }
        Ok(())
    }
}
