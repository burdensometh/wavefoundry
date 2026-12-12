use super::{FrameWriter, Header};
use crate::channel::Capture;
use crate::{Error, Result};
use std::io::Write;

#[derive(Clone, Copy, Debug)]
pub enum Seal {
    Complete,
    Prefix { blocks: u32 },
}

#[derive(Clone, Copy, Debug)]
pub struct PackOptions {
    pub block_ticks: u64,
    pub seal: Seal,
}

impl Default for PackOptions {
    fn default() -> Self {
        Self {
            block_ticks: 4096,
            seal: Seal::Complete,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PackReport {
    pub bytes: u64,
    pub blocks: u32,
    pub sealed: bool,
    pub covered_end: u64,
}

pub fn pack(output: impl Write, capture: &Capture, options: PackOptions) -> Result<PackReport> {
    let header = Header::new(capture.schema().clone(), capture.span(), options.block_ticks)?;
    let total = header.block_count();
    let (blocks, sealed) = match options.seal {
        Seal::Complete => (total, true),
        Seal::Prefix { blocks } if blocks <= total => (blocks, false),
        Seal::Prefix { .. } => return Err(Error::invalid("prefix has more blocks than capture")),
    };

    let mut writer = FrameWriter::begin(output, header)?;
    for _ in 0..blocks {
        writer.write_capture(capture)?;
    }

    if sealed {
        Ok(writer.seal()?.1)
    } else {
        Ok(writer.stop()?.1)
    }
}
