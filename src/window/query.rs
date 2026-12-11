use crate::channel::{Capture, Lane, Schema, Span};
use crate::index::{Archive, ReadWork};
use crate::{Error, Result};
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
            return Err(Error::invalid("at least one lane must be selected"));
        }

        let mut existing = HashSet::with_capacity(names.len());
        let mut selected = Vec::with_capacity(names.len());
        for name in names {
            let index = schema.lane(name)?;
            if !existing.insert(index) {
                return Err(Error::invalid(format!("lane {name} is selected twice")));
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

/// Reads the lanes named by `selection` over `span` and reassembles their
/// clipped runs into one complete [`Capture`].
///
/// Trust boundary: every routed block must have a confirmed WFB1 identity and
/// endpoint range (checked against the directory entry and the header grid),
/// and every *selected* lane payload must pass its own CRC and exact bitstream
/// decode. The frame-wide CRC is not required for a selective read: a damaged
/// payload in an unselected lane therefore does not affect the returned traces.
/// If any selected lane fails verification in any routed block, this returns an
/// error and no [`Window`] is produced — the whole window is rejected rather
/// than returning a partial result.
pub fn fetch<R: Read + Seek>(
    archive: &mut Archive<R>,
    span: Span,
    selection: &LaneSelection,
) -> Result<Window> {
    let selected = selection.choose(archive.header().schema())?;
    let schema = archive.header().schema().selected(&selected)?;
    let mut lanes = vec![Lane::empty(); selected.len()];
    let mut work = ReadWork::default();

    for number in archive.route(span)? {
        let frame = archive.read_frame(number)?;
        let wanted = frame
            .span()
            .intersection(span)
            .ok_or_else(|| Error::format("directory returned a nonintersecting frame"))?;

        work.add_frame(frame.byte_len());
        let decoded = frame.decode_selected(&selected)?;
        for (destination, (_, source)) in lanes.iter_mut().zip(decoded.lanes) {
            work.add_lane(source.bits_used, source.runs_used, frame.span().len());
            let slice = source.lane.slice(wanted)?;
            destination.extend(slice.runs().iter().copied())?;
        }
    }

    Ok(Window { capture: Capture::new(schema, span, lanes)?, work })
}
