use std::io::{self, BufReader, Cursor, Read, Seek, SeekFrom};
use wavefoundry::audit::{self, FirstDiffOutcome, ScanSide};
use wavefoundry::channel;
use wavefoundry::encoder::{self, PackOptions, Seal};
use wavefoundry::index::Archive;
use wavefoundry::window::LaneSelection;

const SPAN_END: u64 = 4096;

/// Deterministic three-lane long capture over absolute ticks `0..4096`.
///
/// Lane run grids are 64, 32 and 128 ticks so different archive block sizes
/// (256 vs 100) produce many misaligned seams.  When `flip_c_run` is set, the
/// `lane-c` run at index 10 (absolute start 1280) changes state in the right
/// capture.
fn long_text(flip_c_run: Option<usize>, clock: u64) -> String {
    let mut text = format!("WFT1 long-rack {clock} 0 {SPAN_END}\n");
    text.push_str("lane lane-a\n");
    for i in 0..64u32 {
        let state = if i % 2 == 0 { '0' } else { '1' };
        text.push_str(&format!("run 64 {state}\n"));
    }
    text.push_str("lane lane-b\n");
    for i in 0..128u32 {
        let state = if i % 2 == 0 { '0' } else { '1' };
        text.push_str(&format!("run 32 {state}\n"));
    }
    text.push_str("lane lane-c\n");
    for i in 0..32u32 {
        let mut state = if i % 2 == 0 { '0' } else { '1' };
        if flip_c_run == Some(i as usize) {
            state = if state == '0' { '1' } else { '0' };
        }
        text.push_str(&format!("run 128 {state}\n"));
    }
    text
}

fn pack(text: &str, block_ticks: u64) -> Vec<u8> {
    let capture = channel::parse(BufReader::new(text.as_bytes())).expect("valid WFT");
    let mut bytes = Vec::new();
    encoder::pack(
        &mut bytes,
        &capture,
        PackOptions { block_ticks, seal: Seal::Complete },
    )
    .expect("packs");
    bytes
}

/// Reader that reports an unexpected EOF for the exact read starting at
/// `fail_offset`, simulating a missing/truncated frame while the directory
/// (located at the end of the file) remains readable.
struct FaultReader {
    inner: Cursor<Vec<u8>>,
    fail_offset: u64,
    fired: bool,
}

impl FaultReader {
    fn new(bytes: Vec<u8>, fail_offset: u64) -> Self {
        Self { inner: Cursor::new(bytes), fail_offset, fired: false }
    }
}

impl Read for FaultReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if !self.fired && !buf.is_empty() && self.inner.position() == self.fail_offset {
            self.fired = true;
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "injected missing frame"));
        }
        self.inner.read(buf)
    }
}

impl Seek for FaultReader {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

#[test]
fn first_diff_finds_earliest_across_different_block_grids_and_stops() {
    let left_bytes = pack(&long_text(None, 600), 256);
    let right_bytes = pack(&long_text(Some(10), 600), 100);
    let mut left = Archive::read(Cursor::new(left_bytes.clone())).unwrap();
    let mut right = Archive::read(Cursor::new(right_bytes.clone())).unwrap();

    let report = audit::first_difference(
        &mut left,
        &mut right,
        wavefoundry::channel::Span::new(0, SPAN_END).unwrap(),
        &LaneSelection::All,
    )
    .unwrap();

    assert_eq!(report.names, vec!["lane-a".to_owned(), "lane-b".to_owned(), "lane-c".to_owned()]);
    assert_eq!(report.original_indices, vec![0, 1, 2]);

    let diff = report.outcome.difference().expect("expected a difference");
    // The planted change starts at absolute tick 1280, inside right block 12
    // [1200,1300) and exactly at the start of left block 5 [1280,1536).
    assert_eq!(diff.tick, 1280);
    assert_eq!(diff.lane, 2);
    assert_eq!(diff.original_lane, 2);
    assert_eq!(diff.lane_name, "lane-c");
    assert_eq!(diff.left, wavefoundry::channel::State::Low);
    assert_eq!(diff.right, wavefoundry::channel::State::High);
    assert_eq!(diff.left_block, 5);
    assert_eq!(diff.right_block, 12);
    // The answer fragment is the merged segment [1280,1300), the portion
    // jointly decoded before the scan stops.
    assert_eq!(diff.span, wavefoundry::channel::Span::new(1280, 1300).unwrap());

    // Early stop at the I/O level: only blocks 0..=5 on the left and
    // 0..=12 on the right were read; everything later is untouched.
    assert_eq!(report.left_work.frames, 6);
    assert_eq!(report.right_work.frames, 13);

    // The exhaustive full-window comparison agrees on the earliest tick,
    // lane and states (its reported hunk may extend past the grid seam).
    let mut full_left = Archive::read(Cursor::new(left_bytes)).unwrap();
    let mut full_right = Archive::read(Cursor::new(right_bytes)).unwrap();
    let full = audit::compare(
        &mut full_left,
        &mut full_right,
        wavefoundry::channel::Span::new(0, SPAN_END).unwrap(),
        &LaneSelection::All,
    )
    .unwrap();
    let first = full.first.expect("full compare must see the same difference");
    assert_eq!((first.span.start(), first.lane, first.left, first.right), (1280, 2, wavefoundry::channel::State::Low, wavefoundry::channel::State::High));
}

#[test]
fn first_diff_equal_pair_verifies_the_entire_requested_range() {
    let left_bytes = pack(&long_text(None, 600), 7);
    let right_bytes = pack(&long_text(None, 600), 13);
    let mut left = Archive::read(Cursor::new(left_bytes)).unwrap();
    let mut right = Archive::read(Cursor::new(right_bytes)).unwrap();
    let span = wavefoundry::channel::Span::new(0, SPAN_END).unwrap();

    let report = audit::first_difference(&mut left, &mut right, span, &LaneSelection::All).unwrap();
    assert_eq!(report.outcome.equal_span(), Some(span));
    // Every routed frame of both layouts was decoded: ceil(4096/7)=586 and
    // ceil(4096/13)=316.  No early stop is allowed on an equal pair.
    assert_eq!(report.left_work.frames, 586);
    assert_eq!(report.right_work.frames, 316);

    let mut left = Archive::read(Cursor::new(pack(&long_text(None, 600), 7))).unwrap();
    let mut right = Archive::read(Cursor::new(pack(&long_text(None, 600), 13))).unwrap();
    let full = audit::compare(&mut left, &mut right, span, &LaneSelection::All).unwrap();
    assert!(full.first.is_none());
    assert!(full.lanes.iter().all(|lane| lane.different == 0));
}

#[test]
fn first_diff_orders_by_absolute_tick_then_original_lane() {
    // Single block per archive so both mismatches live in one merged segment.
    // The lower-numbered lane changes later; the higher-numbered lane changes
    // earlier and must win the earliest-difference report.
    let left = r#"WFT1 order-test 1000 0 512
lane alpha
run 100 0
run 312 1
run 100 0
lane beta
run 50 0
run 50 1
run 300 0
run 112 1
"#;
    let right = r#"WFT1 order-test 1000 0 512
lane alpha
run 100 0
run 312 1
run 100 1
lane beta
run 50 0
run 50 1
run 300 1
run 112 1
"#;
    let left_bytes = pack(left, 1024);
    let right_bytes = pack(right, 1024);
    let mut l = Archive::read(Cursor::new(left_bytes)).unwrap();
    let mut r = Archive::read(Cursor::new(right_bytes)).unwrap();
    let report =
        audit::first_difference(&mut l, &mut r, wavefoundry::channel::Span::new(0, 512).unwrap(), &LaneSelection::All)
            .unwrap();
    let diff = report.outcome.difference().unwrap();
    assert_eq!((diff.tick, diff.original_lane), (100, 1));
    assert_eq!(diff.lane_name, "beta");
    assert_eq!(diff.span, wavefoundry::channel::Span::new(100, 400).unwrap());
    assert_eq!(diff.left, wavefoundry::channel::State::Low);
    assert_eq!(diff.right, wavefoundry::channel::State::High);

    let mut l = Archive::read(Cursor::new(pack(left, 1024))).unwrap();
    let mut r = Archive::read(Cursor::new(pack(right, 1024))).unwrap();
    let full = audit::compare(&mut l, &mut r, wavefoundry::channel::Span::new(0, 512).unwrap(), &LaneSelection::All).unwrap();
    let first = full.first.unwrap();
    assert_eq!((first.span.start(), first.lane), (100, 1));
}

#[test]
fn lane_selection_is_subset_but_keeps_original_schema_order() {
    let left_bytes = pack(&long_text(None, 600), 256);
    let right_bytes = pack(&long_text(Some(10), 600), 100);
    let mut left = Archive::read(Cursor::new(left_bytes)).unwrap();
    let mut right = Archive::read(Cursor::new(right_bytes)).unwrap();

    // Spell the selection in reverse physical order; the report must still use
    // the left archive's original line order and only compare the subset.
    let selection = LaneSelection::Names(vec!["lane-c".to_owned(), "lane-a".to_owned()]);
    let report = audit::first_difference(
        &mut left,
        &mut right,
        wavefoundry::channel::Span::new(0, SPAN_END).unwrap(),
        &selection,
    )
    .unwrap();
    assert_eq!(report.names, vec!["lane-a".to_owned(), "lane-c".to_owned()]);
    assert_eq!(report.original_indices, vec![0, 2]);
    let diff = report.outcome.difference().unwrap();
    assert_eq!((diff.tick, diff.lane, diff.original_lane), (1280, 1, 2));
    assert_eq!(diff.lane_name, "lane-c");

    // Selecting only the untouched lane yields Equal even though lane-c differs.
    let mut left = Archive::read(Cursor::new(pack(&long_text(None, 600), 256))).unwrap();
    let mut right = Archive::read(Cursor::new(pack(&long_text(Some(10), 600), 100))).unwrap();
    let report = audit::first_difference(
        &mut left,
        &mut right,
        wavefoundry::channel::Span::new(0, SPAN_END).unwrap(),
        &LaneSelection::Names(vec!["lane-a".to_owned()]),
    )
    .unwrap();
    assert!(matches!(report.outcome, FirstDiffOutcome::Equal(_)));
}

#[test]
fn checksum_failure_before_the_difference_is_undetermined_with_frontier() {
    let left_bytes = pack(&long_text(None, 600), 256);
    let mut right_bytes = pack(&long_text(Some(10), 600), 100);

    // Corrupt the first payload byte of lane 0 in right block 3
    // ([300,400)).  Payloads start after the 28-byte frame header and the
    // 12-byte per-lane table (3 lanes).
    let healthy = Archive::read(Cursor::new(right_bytes.clone())).unwrap();
    let entry = healthy.entry(3).unwrap();
    let payload_offset = entry.offset() as usize + 28 + 12 * 3;
    right_bytes[payload_offset] ^= 0xFF;

    let mut left = Archive::read(Cursor::new(left_bytes)).unwrap();
    let mut right = Archive::read(Cursor::new(right_bytes)).unwrap();
    let report = audit::first_difference(
        &mut left,
        &mut right,
        wavefoundry::channel::Span::new(0, SPAN_END).unwrap(),
        &LaneSelection::All,
    )
    .unwrap();

    let bad = report.outcome.undetermined().expect("expected undetermined");
    assert_eq!(bad.side, ScanSide::Right);
    assert_eq!(bad.block, Some(3));
    assert_eq!(bad.reached, 300, "verified prefix ends at the boundary where block 3 was prefetched");
    assert_eq!(bad.code, "format");
    assert_eq!(bad.exit_code, 4);
    assert!(bad.reason.contains("checksum mismatch"), "reason was: {}", bad.reason);
    // Only the three frames that decoded before block 3 failed are counted;
    // the rejected frame itself never reaches the work accumulator.
    assert_eq!(report.right_work.frames, 3);
}

#[test]
fn corruption_after_the_answer_is_never_read() {
    let left_bytes = pack(&long_text(None, 600), 256);
    let mut right_bytes = pack(&long_text(Some(10), 600), 100);

    // Corrupt right block 20 ([2000,2100)), far after the answer at tick 1280.
    let healthy = Archive::read(Cursor::new(right_bytes.clone())).unwrap();
    let entry = healthy.entry(20).unwrap();
    let payload_offset = entry.offset() as usize + 28 + 12 * 3;
    right_bytes[payload_offset] ^= 0xFF;

    let mut left = Archive::read(Cursor::new(left_bytes)).unwrap();
    let mut right = Archive::read(Cursor::new(right_bytes)).unwrap();
    let report = audit::first_difference(
        &mut left,
        &mut right,
        wavefoundry::channel::Span::new(0, SPAN_END).unwrap(),
        &LaneSelection::All,
    )
    .unwrap();
    let diff = report.outcome.difference().expect("early answer must win");
    assert_eq!(diff.tick, 1280);
    assert_eq!(report.right_work.frames, 13, "block 20 must never have been read");
}

#[test]
fn missing_frame_is_undetermined_and_reports_the_verified_frontier() {
    let left_bytes = pack(&long_text(None, 600), 256);
    let right_bytes = pack(&long_text(None, 600), 100);
    let offset = Archive::read(Cursor::new(left_bytes.clone()))
        .unwrap()
        .entry(2)
        .unwrap()
        .offset();

    let mut left = Archive::read(FaultReader::new(left_bytes, offset)).unwrap();
    let mut right = Archive::read(Cursor::new(right_bytes)).unwrap();
    let report = audit::first_difference(
        &mut left,
        &mut right,
        wavefoundry::channel::Span::new(0, SPAN_END).unwrap(),
        &LaneSelection::All,
    )
    .unwrap();

    let bad = report.outcome.undetermined().expect("missing frame => undetermined");
    assert_eq!(bad.side, ScanSide::Left);
    assert_eq!(bad.block, Some(2));
    assert_eq!(bad.reached, 512);
    assert_eq!(bad.code, "format");
    assert!(bad.reason.contains("truncated frame 2"), "reason was: {}", bad.reason);
}

#[test]
fn clock_mismatch_is_a_setup_error_not_an_undetermined_report() {
    let left_bytes = pack(&long_text(None, 600), 256);
    let right_bytes = pack(&long_text(None, 1200), 100);
    let mut left = Archive::read(Cursor::new(left_bytes)).unwrap();
    let mut right = Archive::read(Cursor::new(right_bytes)).unwrap();
    let error = audit::first_difference(
        &mut left,
        &mut right,
        wavefoundry::channel::Span::new(0, SPAN_END).unwrap(),
        &LaneSelection::All,
    )
    .expect_err("different clocks are a conflict");
    assert_eq!(error.code(), "conflict");
    assert_eq!(error.exit_code(), 6);
}
