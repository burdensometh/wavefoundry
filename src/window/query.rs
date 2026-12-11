use super::WindowSweep;
use crate::channel::{Capture, Lane, Schema, Span};
use crate::index::{Archive, ReadWork};
use crate::Result;
use std::collections::HashSet;
use std::io::{Read, Seek};

#[derive(Clone, Debug, Default)]
pub enum LaneSelection {
    #[default]
    All,
    Names(Vec<String>),
}

impl LaneSelection {
    pub fn choose(&self, schema: &Schema) -> Result<Vec<usize>> {
        let names = match self {
            Self::All => return Ok((0..schema.names().len()).collect()),
            Self::Names(names) => names,
        };
        if names.is_empty() {
            return Err(crate::Error::invalid("at least one lane must be selected"));
        }

        let mut existing = HashSet::with_capacity(names.len());
        let mut selected = Vec::with_capacity(names.len());
        for name in names {
            let index = schema.lane(name)?;
            if !existing.insert(index) {
                return Err(crate::Error::invalid(format!("lane {name} is selected twice")));
            }
            selected.push(index);
        }
        Ok(selected)
    }
}

#[derive(Debug)]
pub struct Window {
    pub capture: Capture,
    pub work: ReadWork,
}

/// Reads a window by decoding only the stored runs that intersect it. For a
/// sealed WFB2 archive that means each touched lane opens at a checkpoint
/// inside the block, so a narrow request no longer decodes the whole block.
pub fn fetch<R: Read + Seek>(
    archive: &mut Archive<R>,
    span: Span,
    selection: &LaneSelection,
) -> Result<Window> {
    let selected = selection.choose(archive.header().schema())?;
    let schema = archive.header().schema().selected(&selected)?;
    let mut lanes: Vec<Lane> = vec![Lane::empty(); selected.len()];
    let mut sweep = WindowSweep::open(archive, span, selection)?;

    for block in sweep.by_ref() {
        let block = block?;
        for (destination, source) in lanes.iter_mut().zip(block.lanes) {
            destination.extend(source.runs().iter().copied())?;
        }
    }

    Ok(Window { capture: Capture::new(schema, span, lanes)?, work: sweep.work() })
}
