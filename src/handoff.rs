//! Recovery and handoff for recordings that stopped before their directory was
//! published.
//!
//! A live or interrupted recording can hold an intact header (still declaring
//! the originally planned end) followed by several fully written, verified
//! frames and then a partial or absent frame. This module provides two
//! operations on such an *original* file:
//!
//! * [`fetch_prefix`] queries the absolute tick ranges that were already
//!   verified directly from the original, decoding only contiguous complete
//!   frames, and reports exactly which requested segments are missing;
//! * [`handoff_archive`] publishes a new, normally reopenable sealed WFV1
//!   archive containing only the frames that are complete and contiguous from
//!   block zero. Lane schema, clock rate and absolute tick coordinates are
//!   preserved. When block zero is not complete the delivery is refused and no
//!   output is created.
//!
//! Every operation opens the original read-only and writes only through a
//! sibling temporary file followed by an atomic publication step.

use crate::audit::{verify_prefix, PrefixState};
use crate::channel::{Capture, Lane, Span};
use crate::encoder::{publish, Frame, Header, PublishMode};
use crate::index::{
    encode_directory, scan_inventory, BlockEntry, PrefixInventory, PrefixIssue, ReadWork,
    VerifiedBlock,
};
use crate::window::LaneSelection;
use crate::{Error, Result};
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// A window query served from an interrupted original.
#[derive(Debug)]
pub struct PrefixWindow {
    /// The window the operator asked for, in absolute ticks.
    pub requested: Span,
    /// The portion of `requested` backed by verified frames (`None` when the
    /// whole window lies in the unwritten tail).
    pub verified: Option<Span>,
    /// Logical traces over [`Self::verified`], or `None` when there is no
    /// verified tick in the requested window.
    pub capture: Option<Capture>,
    /// Coalesced absolute segments of the requested window that are not
    /// backed by a complete verified frame.
    pub missing: Vec<Span>,
    /// Per planned-block attribution of [`Self::missing`].
    pub missing_blocks: Vec<(u32, Span)>,
    pub work: ReadWork,
}

/// Result of publishing the sealed handoff edition.
#[derive(Debug)]
pub struct HandoffReport {
    pub source: PathBuf,
    pub output: PathBuf,
    pub frames: u32,
    /// Absolute range covered by the delivered frames; the new archive header
    /// declares exactly this span so every normal reader accepts it.
    pub verified_span: Span,
    /// The planned range still remembered by the original capture header.
    pub intended_span: Span,
    pub output_bytes: u64,
    pub source_bytes: u64,
    /// The exact verified frames collected into the delivery, with their
    /// offsets in the original file.
    pub blocks: Vec<VerifiedBlock>,
    /// Why the original's verified prefix stopped.
    pub issue: PrefixIssue,
    /// Absolute segments absent from the delivery (the unverified tail).
    pub missing: Vec<Span>,
}

/// Scan an interrupted original and return its verified-prefix inventory.
pub fn inventory_of(path: impl AsRef<Path>) -> Result<PrefixInventory> {
    let file = File::open(path)?;
    scan_inventory(&mut BufReader::new(file))
}

/// Query `requested` from a raw recording `reader` without a directory. The
/// reader is scanned for the contiguous verified prefix; frames intersecting
/// the verified part of the window are decoded with the requested lanes and
/// every missing segment is reported explicitly.
pub fn fetch_prefix<R: Read + Seek>(
    reader: &mut R,
    requested: Span,
    selection: &LaneSelection,
) -> Result<PrefixWindow> {
    let inventory = scan_inventory(reader)?;
    fetch_prefix_inventory(&inventory, reader, requested, selection)
}

/// Same as [`fetch_prefix`] but reuses an already scanned [`PrefixInventory`].
pub fn fetch_prefix_inventory<R: Read + Seek>(
    inventory: &PrefixInventory,
    reader: &mut R,
    requested: Span,
    selection: &LaneSelection,
) -> Result<PrefixWindow> {
    let header = &inventory.header;
    let intended = header.span();
    if !intended.encloses(requested) {
        return Err(Error::invalid(format!(
            "window {requested} starts outside planned capture {intended}"
        )));
    }

    let missing = inventory.missing_within(requested);
    let missing_blocks = inventory
        .missing_blocks()
        .into_iter()
        .filter(|(_, span)| span.intersection(requested).is_some())
        .collect();
    let verified_part = inventory.verified_part_of(requested);

    let mut work = ReadWork::default();
    let Some(verified_part) = verified_part else {
        return Ok(PrefixWindow {
            requested,
            verified: None,
            capture: None,
            missing,
            missing_blocks,
            work,
        });
    };

    let selected = selection.choose(header.schema())?;
    let schema = header.schema().selected(&selected)?;
    let mut lanes = vec![Lane::empty(); selected.len()];

    let first = header
        .block_at(verified_part.start())
        .ok_or_else(|| Error::format("verified window starts outside its header"))?;
    let last = header
        .block_at(verified_part.end() - 1)
        .ok_or_else(|| Error::format("verified window ends outside its header"))?;

    for number in first..=last {
        let block = inventory
            .blocks
            .get(number as usize)
            .ok_or_else(|| Error::format(format!("verified block {number} missing from prefix inventory")))?;
        reader.seek(SeekFrom::Start(block.offset))?;
        let mut bytes = vec![0u8; block.length as usize];
        reader.read_exact(&mut bytes)?;
        let frame = Frame::parse(bytes, number, header)?;

        let wanted = frame
            .span()
            .intersection(verified_part)
            .ok_or_else(|| Error::format("prefix frame returned a nonintersecting range"))?;

        work.add_frame(frame.byte_len());
        let decoded = frame.decode_selected(&selected)?;
        for (destination, (_, source)) in lanes.iter_mut().zip(decoded.lanes) {
            work.add_lane(source.bits_used, source.runs_used, frame.span().len());
            let slice = source.lane.slice(wanted)?;
            destination.extend(slice.runs().iter().copied())?;
        }
    }

    let capture = Capture::new(schema, verified_part, lanes)?;
    Ok(PrefixWindow {
        requested,
        verified: Some(verified_part),
        capture: Some(capture),
        missing,
        missing_blocks,
        work,
    })
}

/// Refuse to write a delivery onto the live original itself, including via a
/// different path spelling, symlink or hard link. Any publication mode would
/// otherwise rename or link over the evidence file.
fn ensure_distinct_files(source: &Path, output: &Path) -> Result<()> {
    if source == output {
        return Err(Error::conflict(format!(
            "handoff output must differ from the original recording: {}",
            source.display()
        )));
    }

    if let (Ok(source_canonical), Ok(output_canonical)) =
        (fs::canonicalize(source), fs::canonicalize(output))
    {
        if source_canonical == output_canonical {
            return Err(Error::conflict(format!(
                "handoff output resolves to the original recording: {}",
                source.display()
            )));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if let (Ok(source_meta), Ok(output_meta)) =
                (fs::metadata(&source_canonical), fs::metadata(&output_canonical))
            {
                if source_meta.dev() == output_meta.dev()
                    && source_meta.ino() == output_meta.ino()
                {
                    return Err(Error::conflict(format!(
                        "handoff output is the same file as the original recording (inode {})",
                        source_meta.ino()
                    )));
                }
            }
        }
        return Ok(());
    }

    // The destination does not exist yet: compare canonical parent directories
    // plus file names so `dir/./original.wfv` cannot alias `dir/original.wfv`.
    if !output.exists() {
        let source_name = source.file_name();
        let output_name = output.file_name();
        if source_name.is_some() && source_name == output_name {
            if let (Some(source_parent), Some(output_parent)) = (source.parent(), output.parent()) {
                let source_parent = if source_parent.as_os_str().is_empty() {
                    Path::new(".")
                } else {
                    source_parent
                };
                let output_parent = if output_parent.as_os_str().is_empty() {
                    Path::new(".")
                } else {
                    output_parent
                };
                if let (Ok(source_parent), Ok(output_parent)) =
                    (fs::canonicalize(source_parent), fs::canonicalize(output_parent))
                {
                    if source_parent == output_parent {
                        return Err(Error::conflict(format!(
                            "handoff output would overwrite the original recording: {}",
                            source.display()
                        )));
                    }
                }
            }
        }
    }
    Ok(())
}

/// Build the sealed handoff edition from the contiguous verified prefix of
/// `source` and publish it at `output`.
///
/// The source is opened read-only and never modified. The delivered file is a
/// standard sealed WFV1 archive: a fresh header spanning exactly the verified
/// prefix (same identity, lane order and labels, clock rate, block grid and
/// absolute ticks), followed by byte-for-byte copies of the verified frames
/// and a freshly encoded directory plus trailer. The result is reopened and
/// fully verified before success is reported.
///
/// When no complete verified frame exists (the first frame is absent,
/// truncated or invalid) this returns an error without creating `output`.
pub fn handoff_archive(
    source: impl AsRef<Path>,
    output: impl AsRef<Path>,
    mode: PublishMode,
) -> Result<HandoffReport> {
    let source = source.as_ref();
    let output = output.as_ref();
    ensure_distinct_files(source, output)?;

    let source_file = File::open(source)?;
    let source_bytes = source_file.metadata()?.len();
    let mut reader = BufReader::new(source_file);
    let inventory = scan_inventory(&mut reader)?;

    if inventory.blocks.is_empty() {
        return Err(Error::format(format!(
            "handoff refused: first frame of {} is not complete and verified ({})",
            source.display(),
            inventory.issue
        )));
    }

    let verified_span = Span::new(inventory.header.span().start(), inventory.verified_end)?;
    // Same schema/clock/grid; only the declared exclusive end moves to the
    // confirmed prefix boundary. All absolute tick values stay unchanged.
    let header = Header::new(
        inventory.header.schema().clone(),
        verified_span,
        inventory.header.block_ticks(),
    )?;
    let header_bytes = header.encode()?;
    let blocks: Vec<VerifiedBlock> = inventory.blocks.clone();
    let intended_span = inventory.header.span();
    let missing = inventory.missing_ranges();
    let issue = inventory.issue.clone();
    let frame_count = blocks.len() as u32;

    let output_bytes = publish(output, mode, |out: &mut BufWriter<File>| -> Result<u64> {
        out.write_all(&header_bytes)?;
        let mut offset = header_bytes.len() as u64;
        let mut entries = Vec::with_capacity(blocks.len());

        for block in &blocks {
            reader.seek(SeekFrom::Start(block.offset))?;
            let mut frame_bytes = vec![0u8; block.length as usize];
            reader.read_exact(&mut frame_bytes)?;
            // The frames were fully verified while scanning; parse once against
            // the delivery header to prove their absolute grid spans still match.
            let frame = Frame::parse(frame_bytes, block.number, &header)?;
            debug_assert_eq!(frame.span(), block.span);
            out.write_all(frame.bytes())?;
            entries.push(BlockEntry::new(
                block.number,
                block.span,
                offset,
                block.length,
            ));
            offset = offset
                .checked_add(u64::from(block.length))
                .ok_or_else(|| Error::limit("handoff byte position overflows u64"))?;
        }

        let directory = encode_directory(&entries, offset)?;
        out.write_all(&directory)?;
        Ok(offset + directory.len() as u64)
    })?;

    // Prove the handoff edition reopens through the ordinary sealed path and
    // every frame/lane/checksum/bitstream verifies. Remove a bad delivery so
    // callers never receive an archive that cannot be reopened.
    match verify_prefix(output)? {
        PrefixState::Sealed { frames, .. } if frames == frame_count => {}
        state => {
            let _ = fs::remove_file(output);
            return Err(Error::format(format!(
                "handoff edition failed reopen verification: {state:?}"
            )));
        }
    }

    Ok(HandoffReport {
        source: source.to_path_buf(),
        output: output.to_path_buf(),
        frames: frame_count,
        verified_span,
        intended_span,
        output_bytes,
        source_bytes,
        blocks,
        issue,
        missing,
    })
}

/// Recovery-vocabulary alias for [`handoff_archive`].
pub fn recover(
    source: impl AsRef<Path>,
    output: impl AsRef<Path>,
    mode: PublishMode,
) -> Result<HandoffReport> {
    handoff_archive(source, output, mode)
}

/// Alias emphasizing that the published artifact is a sealed prefix edition.
pub fn seal_prefix(
    source: impl AsRef<Path>,
    output: impl AsRef<Path>,
    mode: PublishMode,
) -> Result<HandoffReport> {
    handoff_archive(source, output, mode)
}
