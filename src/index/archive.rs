use super::directory::read_directory;
use super::BlockEntry;
use crate::channel::Span;
use crate::encoder::{read_header, Frame, Header};
use crate::{Error, Result};
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::ops::RangeInclusive;
use std::path::Path;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ReadWork {
    pub frames: u64,
    pub bytes: u64,
    pub lane_bytes: u64,
    pub bits: u64,
    pub runs: u64,
    pub ticks: u128,
}

impl ReadWork {
    pub fn add_frame(&mut self, bytes: usize) {
        self.frames += 1;
        self.bytes += bytes as u64;
    }

    pub fn add_lane(&mut self, bit_count: u32, run_count: u32, tick_count: u64) {
        self.lane_bytes += u64::from(bit_count.div_ceil(8));
        self.bits += u64::from(bit_count);
        self.runs += u64::from(run_count);
        self.ticks += u128::from(tick_count);
    }

    pub fn combine(&mut self, other: Self) {
        self.frames += other.frames;
        self.bytes += other.bytes;
        self.lane_bytes += other.lane_bytes;
        self.bits += other.bits;
        self.runs += other.runs;
        self.ticks += other.ticks;
    }
}

pub struct Archive<R> {
    reader: R,
    header: Header,
    entries: Vec<BlockEntry>,
    file_len: u64,
}

impl Archive<BufReader<File>> {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::read(BufReader::new(File::open(path)?))
    }
}

impl<R: Read + Seek> Archive<R> {
    pub fn read(mut reader: R) -> Result<Self> {
        reader.seek(SeekFrom::Start(0))?;
        let (header, first_frame) = read_header(&mut reader)?;
        let file_len = reader.seek(SeekFrom::End(0))?;
        let entries = read_directory(&mut reader, &header, first_frame, file_len)?;
        Ok(Self { reader, header, entries, file_len })
    }

    pub fn header(&self) -> &Header {
        &self.header
    }

    pub fn len_bytes(&self) -> u64 {
        self.file_len
    }

    pub fn entries(&self) -> &[BlockEntry] {
        &self.entries
    }

    pub fn route(&self, span: Span) -> Result<RangeInclusive<u32>> {
        let first = self
            .header
            .block_at(span.start())
            .ok_or_else(|| Error::invalid(format!("window {span} starts outside capture")))?;
        let last = self
            .header
            .block_at(span.end() - 1)
            .ok_or_else(|| Error::invalid(format!("window {span} ends outside capture")))?;
        Ok(first..=last)
    }

    pub fn entry(&self, number: u32) -> Result<BlockEntry> {
        self.entries
            .get(number as usize)
            .copied()
            .ok_or_else(|| Error::invalid(format!("no directory entry for block {number}")))
    }

    pub fn read_frame(&mut self, number: u32) -> Result<Frame> {
        let entry = self.entry(number)?;
        self.reader.seek(SeekFrom::Start(entry.offset()))?;
        let mut bytes = vec![0; entry.length() as usize];
        match self.reader.read_exact(&mut bytes) {
            Ok(()) => Frame::parse(bytes, entry.number(), &self.header),
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => {
                Err(Error::format(format!("truncated frame {number} at byte {}", entry.offset())))
            }
            Err(error) => Err(error.into()),
        }
    }

    pub fn into_inner(self) -> R {
        self.reader
    }
}
