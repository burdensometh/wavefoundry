use super::Header;
use crate::bitstream::wire::{append_crc, append_u32, append_u64, checked_payload, Wire};
use crate::bitstream::{
    checkpoints, crc32, decode, encode, Checkpoint, DecodedLane, RunCursor,
};
use crate::channel::{Capture, Span, State};
use crate::{Error, Result};
use std::ops::Range;

const FRAME_MARK_NEW: &[u8; 4] = b"WFB2";
const FRAME_MARK_LEGACY: &[u8; 4] = b"WFB1";
pub(crate) const FRAME_FIXED: usize = 8;
pub(crate) const MAX_FRAME_BYTES: usize = 32 * 1024 * 1024;
const TABLE_ENTRY: usize = 12;
const FRAME_HEADER: usize = 28;
/// Per lane a WFB2 frame stores a checkpoint count, then that many records.
/// Each record is (run index u32, bit offset u32, previous state u8, tick u64,
/// reserved u8) = 18 bytes. The reserved byte keeps the record a fixed width
/// and must be zero.
const CHECKPOINT_BYTES: usize = 18;
const NO_PREVIOUS: u8 = 0xff;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FrameLane {
    pub bit_len: u32,
    pub run_count: u32,
    pub checksum: u32,
    bytes: Range<usize>,
    checkpoints: Range<usize>,
}

impl FrameLane {
    pub fn range(&self) -> Range<usize> {
        self.bytes.clone()
    }

    /// Byte range of this lane's checkpoint table, or an empty range for a
    /// legacy WFB1 frame (whose checkpoints are reconstructed on demand).
    pub fn checkpoint_range(&self) -> Range<usize> {
        self.checkpoints.clone()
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
    if &fixed[..4] != FRAME_MARK_NEW && &fixed[..4] != FRAME_MARK_LEGACY {
        return Err(Error::format("frame marker mismatch"));
    }
    let mut wire = Wire::new(fixed);
    wire.take(4)?;
    let length = wire.u32()? as usize;
    if !(FRAME_HEADER + TABLE_ENTRY + 5..=MAX_FRAME_BYTES).contains(&length) {
        return Err(Error::format("frame length outside supported range"));
    }
    Ok(length)
}

fn encode_checkpoints(entries: &[Checkpoint]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + entries.len() * CHECKPOINT_BYTES);
    append_u32(&mut out, entries.len() as u32);
    for entry in entries {
        append_u32(&mut out, entry.run);
        append_u32(&mut out, entry.bit_offset);
        out.push(entry.previous.map_or(NO_PREVIOUS, State::code));
        append_u64(&mut out, entry.tick);
        out.push(0);
    }
    out
}

fn read_checkpoint(payload: &[u8], position: usize) -> Result<Checkpoint> {
    let row = payload
        .get(position..position + CHECKPOINT_BYTES)
        .ok_or_else(|| Error::format("checkpoint record is truncated"))?;
    let run = u32::from_le_bytes(row[0..4].try_into().expect("exact field width"));
    let bit_offset = u32::from_le_bytes(row[4..8].try_into().expect("exact field width"));
    let previous = row[8];
    let tick = u64::from_le_bytes(row[9..17].try_into().expect("exact field width"));
    if row[17] != 0 {
        return Err(Error::format("checkpoint record has a nonzero reserved byte"));
    }
    let previous = if previous == NO_PREVIOUS {
        None
    } else {
        Some(State::from_code(previous)?)
    };
    Ok(Checkpoint { run, bit_offset, tick, previous })
}

pub(super) fn write_frame(header: &Header, capture: &Capture, number: u32) -> Result<Vec<u8>> {
    let span = header.block_span(number)?;
    let lane_count = capture.lanes().len();
    let mut bytes = FRAME_MARK_NEW.to_vec();
    append_u32(&mut bytes, 0);
    append_u32(&mut bytes, number);
    append_u64(&mut bytes, span.start());
    append_u64(&mut bytes, span.end());

    let mut payloads = Vec::with_capacity(lane_count);
    let mut tables = Vec::with_capacity(lane_count);
    let mut encoded_len = 0;
    let mut table_len = 0;
    for lane in capture.lanes() {
        // A block's lane may begin mid-run; checkpoints are computed over the
        // block-local runs, exactly the ones the payload stores.
        let encoded = encode(&lane.slice(span)?, span)?;
        let table = checkpoints(&encoded.bits.bytes, encoded.bits.bits, encoded.run_count, span)?;
        let table_bytes = encode_checkpoints(&table);
        append_u32(&mut bytes, encoded.bits.bits);
        append_u32(&mut bytes, encoded.run_count);
        append_u32(&mut bytes, crc32(&encoded.bits.bytes));
        encoded_len += encoded.bits.bytes.len();
        table_len += table_bytes.len();
        if FRAME_HEADER + TABLE_ENTRY * lane_count + table_len + encoded_len + 4 > MAX_FRAME_BYTES {
            return Err(Error::limit(format!("frame {number} exceeds encoded byte budget")));
        }
        payloads.push(encoded.bits.bytes);
        tables.push(table_bytes);
    }

    for table in tables {
        bytes.extend_from_slice(&table);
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
    pub fn parse(bytes: Vec<u8>, expected: u32, header: &Header) -> Result<Self> {
        let payload = checked_payload(&bytes, &format!("frame {expected}"))?;
        let mut wire = Wire::new(payload);
        let new_layout = payload.starts_with(FRAME_MARK_NEW);
        wire.expect(if new_layout { FRAME_MARK_NEW } else { FRAME_MARK_LEGACY }, "frame")?;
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

        let lane_count = header.schema().names().len();
        let table_end = FRAME_HEADER + TABLE_ENTRY * lane_count;
        let mut notes = Vec::with_capacity(lane_count);
        for lane in 0..lane_count {
            let bit_len = wire.u32()?;
            let run_count = wire.u32()?;
            let checksum = wire.u32()?;
            if run_count == 0 || u64::from(run_count) > span.len() || bit_len == 0 {
                return Err(Error::format(format!("invalid frame {expected} lane {lane} declaration")));
            }
            notes.push((bit_len, run_count, checksum));
        }

        // Walk the checkpoint tables (WFB2) to find where the bit payloads
        // begin, and remember each lane's table range.
        let mut tables = vec![0..0; lane_count];
        let mut after_tables = table_end;
        if new_layout {
            for lane in 0..lane_count {
                let count = u32::from_le_bytes(
                    payload
                        .get(after_tables..after_tables + 4)
                        .ok_or_else(|| Error::format(format!("frame {expected} lane {lane} checkpoint table is truncated")))?
                        .try_into()
                        .expect("exact field width"),
                ) as usize;
                let end = after_tables
                    .checked_add(4 + count * CHECKPOINT_BYTES)
                    .filter(|&end| end <= payload.len())
                    .ok_or_else(|| Error::format(format!("frame {expected} lane {lane} checkpoint table is truncated")))?;
                tables[lane] = after_tables..end;
                after_tables = end;
            }
        } else {
            // Legacy frames have no checkpoint tables; payloads begin directly
            // after the fixed lane table.
            after_tables = table_end;
        }

        let mut offset = after_tables;
        let mut lanes = Vec::with_capacity(lane_count);
        for (lane, &(bit_len, run_count, checksum)) in notes.iter().enumerate() {
            if new_layout {
                let table = &tables[lane];
                let count = (table.len() - 4) / CHECKPOINT_BYTES;
                let mut position = table.start + 4;
                let mut prior_run = 0u32;
                for index in 0..count {
                    let row = read_checkpoint(payload, position)?;
                    position += CHECKPOINT_BYTES;
                    // Stored tables describe interior runs only: each row names
                    // a run after the first, ordered, with a known predecessor.
                    let ordered = row.run > prior_run
                        && row.run < run_count
                        && row.bit_offset <= bit_len
                        && row.tick > span.start()
                        && row.tick < span.end()
                        && row.previous.is_some();
                    if !ordered {
                        return Err(Error::format(format!(
                            "frame {expected} lane {lane} checkpoint {index} is outside its lane"
                        )));
                    }
                    prior_run = row.run;
                }
            }
            let next = offset + bit_len.div_ceil(8) as usize;
            if next > payload.len() {
                return Err(Error::format(format!("frame {expected} lane {lane} crosses end of frame")));
            }
            lanes.push(FrameLane { bit_len, run_count, checksum, bytes: offset..next, checkpoints: tables[lane].clone() });
            offset = next;
        }
        if offset != payload.len() {
            return Err(Error::format(format!("unexpected bytes at end of frame {expected}")));
        }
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
            return Err(Error::format(format!("frame {} lane {lane} checksum mismatch", self.number)));
        }
        Ok((meta, bytes))
    }

    /// The lane's checkpoint table. WFB2 frames read it from their stored copy;
    /// legacy frames reconstruct it by scanning the payload once.
    pub fn checkpoints(&self, lane: usize) -> Result<Vec<Checkpoint>> {
        let meta = self
            .lanes
            .get(lane)
            .ok_or_else(|| Error::invalid("lane index outside frame"))?;
        let (_, bytes) = self.lane_payload(lane)?;
        if meta.checkpoints.is_empty() {
            return checkpoints(bytes, meta.bit_len, meta.run_count, self.span);
        }
        let count = (meta.checkpoints.len() - 4) / CHECKPOINT_BYTES;
        let mut out = Vec::with_capacity(count);
        let mut position = meta.checkpoints.start + 4;
        for _ in 0..count {
            out.push(read_checkpoint(&self.bytes, position)?);
            position += CHECKPOINT_BYTES;
        }
        Ok(out)
    }

    pub fn cursor(&self, lane: usize) -> Result<RunCursor<'_>> {
        let (meta, bytes) = self.lane_payload(lane)?;
        RunCursor::new(bytes, meta.bit_len, meta.run_count, self.span)
    }

    /// Decodes stored runs `[first, first + count)` of one lane, using a
    /// previously read checkpoint table. Prefer this when the caller already
    /// holds the table, to avoid reconstructing it twice.
    pub fn decode_lane_range_with(
        &self,
        lane: usize,
        table: &[Checkpoint],
        first: u32,
        count: Option<u32>,
    ) -> Result<DecodedLane> {
        let (meta, bytes) = self.lane_payload(lane)?;
        crate::bitstream::decode_range(
            bytes, meta.bit_len, meta.run_count, self.span, table, first, count,
        )
        .map_err(|error| Error::format(format!("frame {} lane {lane}: {error}", self.number)))
    }

    /// Decodes stored runs `[first, first + count)` of one lane. It opens the
    /// checkpoint preceding `first`, so the decoder touches at most
    /// `CHECKPOINT_INTERVAL` extra runs plus the requested range rather than
    /// the whole block. `first` must be a stored-run index.
    pub fn decode_lane_range(
        &self,
        lane: usize,
        first: u32,
        count: Option<u32>,
    ) -> Result<DecodedLane> {
        let table = self.checkpoints(lane)?;
        self.decode_lane_range_with(lane, &table, first, count)
    }

    pub fn decode_lane(&self, lane: usize) -> Result<DecodedLane> {
        let (meta, bytes) = self.lane_payload(lane)?;
        decode(bytes, meta.bit_len, meta.run_count, self.span).map_err(|error| {
            Error::format(format!("frame {} lane {lane}: {error}", self.number))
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

    pub fn verify(&self) -> Result<()> {
        for lane in 0..self.lanes.len() {
            let mut cursor = self.cursor(lane)?;
            while cursor.next_run()?.is_some() {}
            cursor.finish()?;
            // A stored table must agree with the bitstream that it describes.
            if !self.lanes[lane].checkpoints.is_empty() {
                let stored = self.checkpoints(lane)?;
                let (meta, bytes) = self.lane_payload(lane)?;
                let derived = checkpoints(bytes, meta.bit_len, meta.run_count, self.span)?;
                if derived != stored {
                    return Err(Error::format(format!(
                        "frame {} lane {lane} checkpoint table contradicts its payload",
                        self.number
                    )));
                }
            }
        }
        Ok(())
    }
}
