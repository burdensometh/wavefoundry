use crate::channel::Span;
use crate::index::Archive;
use crate::Result;
use std::io::{Read, Seek};
use std::ops::Range;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LaneInventory {
    pub block: u32,
    pub span: Span,
    pub lane: String,
    pub bytes: Range<u64>,
    pub checkpoints: Range<u64>,
    pub bits: u32,
    pub runs: u32,
    pub checksum: u32,
}

pub fn block_inventory<R: Read + Seek>(
    archive: &mut Archive<R>,
    block: u32,
) -> Result<Vec<LaneInventory>> {
    let entry = archive.entry(block)?;
    let frame = archive.read_frame(block)?;
    let names = archive.header().schema().names();
    let mut inventory = Vec::with_capacity(names.len());

    for (name, meta) in names.iter().zip(frame.lanes()) {
        let range = meta.range();
        let table = meta.checkpoint_range();
        inventory.push(LaneInventory {
            block,
            span: frame.span(),
            lane: name.clone(),
            bytes: entry.offset() + range.start as u64..entry.offset() + range.end as u64,
            checkpoints: entry.offset() + table.start as u64..entry.offset() + table.end as u64,
            bits: meta.bit_len,
            runs: meta.run_count,
            checksum: meta.checksum,
        });
    }
    Ok(inventory)
}
