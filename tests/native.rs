use std::io::{BufReader, Cursor};
use wavefoundry::audit::{self, PrefixState};
use wavefoundry::bitstream;
use wavefoundry::channel::{self, Span, State};
use wavefoundry::encoder::{self, Header, PackOptions, Seal};
use wavefoundry::index::{self, Archive};
use wavefoundry::window::{
    self, CombineMode, GateOptions, LaneSelection, Strobe, WindowSweep,
};

fn sample() -> channel::Capture {
    channel::parse(BufReader::new(&include_bytes!("../fixtures/valve-rack.wft")[..])).unwrap()
}

fn archive(block_ticks: u64) -> Vec<u8> {
    let mut bytes = Vec::new();
    encoder::pack(
        &mut bytes,
        &sample(),
        PackOptions { block_ticks, seal: Seal::Complete },
    )
    .unwrap();
    bytes
}

#[test]
fn lane_bit_windows_are_exact() {
    let capture = sample();
    for lane in capture.lanes() {
        let coded = bitstream::encode(lane, capture.span()).unwrap();
        let decoded = bitstream::decode(
            &coded.bits.bytes, coded.bits.bits, coded.run_count, capture.span()
        )
        .unwrap();
        assert_eq!(decoded.lane, *lane);
        assert_eq!(decoded.bits_used, coded.bits.bits);
        let short = &coded.bits.bytes[..coded.bits.bytes.len() - 1];
        assert!(bitstream::decode(short, coded.bits.bits, coded.run_count, capture.span()).is_err());
    }
}

#[test]
fn window_order_and_frame_seams_round_trip() {
    let mut archive = Archive::read(Cursor::new(archive(5))).unwrap();
    let span = Span::new(103, 121).unwrap();
    let selection = LaneSelection::Names(vec!["trigger".into(), "source".into()]);
    let slice = window::fetch(&mut archive, span, &selection).unwrap();
    let expected = sample().slice(span, &[1, 0]).unwrap();
    assert_eq!(slice.capture, expected);
    assert_eq!(slice.work.frames, 5);
    assert_eq!(slice.capture.lanes()[1].state_at(119), Some(State::Masked));
}

#[test]
fn event_ingestion_matches_run_capture() {
    let input = BufReader::new(&include_bytes!("../fixtures/valve-rack.events")[..]);
    let collected = channel::EventInput::open(input).unwrap().read_capture().unwrap();
    assert_eq!(collected, sample());
}

#[test]
fn verify_and_logical_comparison_agree_across_layouts() {
    let mut left = Archive::read(Cursor::new(archive(4))).unwrap();
    let mut right = Archive::read(Cursor::new(archive(7))).unwrap();
    let span = sample().span();
    let strict = audit::compare(&mut left, &mut right, span, &LaneSelection::All).unwrap();
    assert!(strict.first.is_none());
    assert!(strict.lanes.iter().all(|lane| lane.equal == 24 && lane.different == 0));
    let hunks = audit::hunks(&mut left, &mut right, span, &LaneSelection::All).unwrap();
    assert!(hunks.hunks.is_empty());
    let a = audit::fingerprint(&mut left, span, &LaneSelection::All).unwrap();
    let b = audit::fingerprint(&mut right, span, &LaneSelection::All).unwrap();
    assert_eq!(a.lanes, b.lanes);
    let verified = audit::integrity(&mut left).unwrap();
    assert_eq!(verified.lanes[0].1.masked, 4);
    assert_eq!(verified.lanes[0].1.runs, 4);
    assert_eq!(audit::profile(&mut right).unwrap().lanes[0].logical_runs, 4);
}

#[test]
fn frame_writer_only_commits_a_complete_frame() {
    let capture = sample();
    let header = Header::new(capture.schema().clone(), capture.span(), 8).unwrap();
    let mut recorder = encoder::FrameWriter::begin(Vec::<u8>::new(), header).unwrap();
    let part = capture.slice(Span::new(100, 108).unwrap(), &[0, 1]).unwrap();
    assert!(recorder.push_capture(&capture).is_err());
    assert_eq!(recorder.drain().unwrap().blocks, 0);
    assert_eq!(recorder.push_capture(&part).unwrap().number(), 0);
    let (bytes, state) = recorder.stop().unwrap();
    assert!(!state.sealed);
    assert_eq!(state.covered_end, 108);
    let scan = index::scan_prefix(Cursor::new(bytes)).unwrap();
    assert_eq!(scan.frames, 1);
    assert_eq!(scan.covered_end, 108);
    assert!(matches!(scan.issue, index::PrefixIssue::MissingFrame { number: 1, .. }));
}

#[test]
fn known_high_mask_and_strobe_behave_across_layout_boundaries() {
    let mut archive = Archive::read(Cursor::new(archive(4))).unwrap();
    let span = Span::new(100, 124).unwrap();
    let all = LaneSelection::All;
    let report = window::coincidence(&mut archive, span, &all, 2).unwrap();
    assert_eq!((report.confirmed_ticks, report.unresolved_ticks, report.rejected_ticks), (8, 0, 16));
    let gate = window::gate(
        &mut archive, span, &all,
        GateOptions { mode: CombineMode::AllHigh, dwell: 5, lane: "qualified" },
    )
    .unwrap();
    assert_eq!(gate.capture.lanes()[0].state_at(107), Some(State::Low));
    assert_eq!(gate.capture.lanes()[0].state_at(115), Some(State::High));
    assert_eq!(gate.capture.lanes()[0].state_at(116), Some(State::Low));
    let bus = window::sample_bus(
        &mut archive, span, "trigger", &["source".into()], Strobe::Rising
    )
    .unwrap();
    assert_eq!(bus.words.len(), 1);
    assert_eq!((bus.words[0].tick, bus.words[0].value, bus.words[0].known), (108, 1, 1));
}

#[test]
fn reader_reports_a_partially_flushed_last_frame() {
    let complete = archive(8);
    let indexed = Archive::read(Cursor::new(&complete)).unwrap();
    let entry = indexed.entry(2).unwrap();
    let end = (entry.offset() + u64::from(entry.length() / 2)) as usize;
    let state = index::scan_prefix(Cursor::new(&complete[..end])).unwrap();
    assert_eq!((state.frames, state.covered_end), (2, 116));
    assert!(matches!(state.issue, index::PrefixIssue::PartialFrame { number: 2, .. }));
}

#[test]
fn workflow_checks_publish_and_reopen_paths() {
    use std::fs;
    let dir = std::env::temp_dir().join(format!("wavefoundry-tests-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(dir.clone());
    let original = dir.join("original.wfv");
    let unsealed = dir.join("unsealed.wfv");
    encoder::publish(&original, encoder::PublishMode::CreateNew, |output| {
        encoder::pack(output, &sample(), PackOptions { block_ticks: 8, seal: Seal::Complete })
    })
    .unwrap();
    let mut capture = Archive::open(&original).unwrap();
    encoder::replay(
        &mut capture, sample().span(), &LaneSelection::All, &unsealed, 8,
        Some(2), encoder::RecordingPolicy { flush_every: 1 },
    )
    .unwrap();
    assert!(matches!(audit::verify_prefix(unsealed).unwrap(), PrefixState::Prefix(_)));
    assert!(matches!(audit::verify_prefix(original).unwrap(), PrefixState::Sealed { frames: 3, .. }));
}

fn dense_capture(block_ticks: u64) -> channel::Capture {
    // One lane flips on every tick; a second lane stays low. This stresses the
    // per-block run tables and the narrow-window decode budget.
    let span = Span::new(0, block_ticks * 3).unwrap();
    let flips = (0..span.len())
        .map(|tick| {
            let state = if tick % 2 == 0 { State::Low } else { State::High };
            channel::Run::new(Span::from_length(tick, 1).unwrap(), state)
        })
        .collect::<Vec<_>>();
    let quiet = channel::Lane::single(span, State::Low);
    let schema = channel::Schema::new(
        "dense".into(),
        channel::Clock::new(1_000).unwrap(),
        vec!["flip".into(), "quiet".into()],
    )
    .unwrap();
    channel::Capture::new(schema, span, vec![channel::Lane::new(flips).unwrap(), quiet]).unwrap()
}

#[test]
fn narrow_window_decodes_a_bounded_number_of_runs() {
    use wavefoundry::bitstream::CHECKPOINT_INTERVAL;
    let capture = dense_capture(4096);
    let mut bytes = Vec::new();
    encoder::pack(
        &mut bytes,
        &capture,
        PackOptions { block_ticks: 4096, seal: Seal::Complete },
    )
    .unwrap();
    let mut archive = Archive::read(Cursor::new(bytes)).unwrap();
    // A single 16-tick window in the middle of block 1. Without checkpoints
    // this decodes 4096 stored runs for the flipping lane; with them it must
    // stay within the intersected run span plus one checkpoint interval.
    let span = Span::new(4096 + 2000, 4096 + 2016).unwrap();
    let window = window::fetch(&mut archive, span, &LaneSelection::All).unwrap();
    assert_eq!(window.capture.lanes()[0].state_at(4096 + 2000), Some(State::Low));
    assert_eq!(window.capture.lanes()[0].state_at(4096 + 2001), Some(State::High));

    let per_lane_budget = CHECKPOINT_INTERVAL + 16 + 2;
    assert!(
        window.work.runs <= u64::from(per_lane_budget) * 2,
        "narrow window decoded {} runs, expected at most {}",
        window.work.runs,
        per_lane_budget * 2,
    );
    // The stated budget: a 16-tick read decodes at most 128 stored runs per
    // selected lane per touched block, so at most 256 across two lanes.
    assert!(window.work.runs <= 128 * 2);
    assert!(window.work.frames == 1);

    // A window that straddles a block seam touches two blocks. Each lane pays
    // the same bounded cost per block, still within 128 runs per lane per block.
    let seam = Span::new(4096 - 8, 4096 + 8).unwrap();
    let across = window::fetch(&mut archive, seam, &LaneSelection::All).unwrap();
    assert_eq!(across.work.frames, 2);
    assert!(across.work.runs <= 128 * 2 * 2);
    assert_eq!(across.capture.lanes()[0].state_at(4095), Some(State::High));
    assert_eq!(across.capture.lanes()[0].state_at(4096), Some(State::Low));

    // Full verification still walks every stored run of every block: 4096
    // flipping runs per block plus one quiet run per block.
    let verified = audit::integrity(&mut archive).unwrap();
    assert_eq!(verified.work.runs, 4096 * 3 + 3);
}

#[test]
fn dense_checkpoints_keep_seams_and_silences_exact() {
    let capture = dense_capture(70);
    let mut bytes = Vec::new();
    encoder::pack(
        &mut bytes,
        &capture,
        PackOptions { block_ticks: 70, seal: Seal::Complete },
    )
    .unwrap();
    let mut archive = Archive::read(Cursor::new(bytes)).unwrap();
    // Straddle the 70-tick block seam and assert physical run continuity.
    let span = Span::new(65, 76).unwrap();
    let a = window::fetch(&mut archive, span, &LaneSelection::All).unwrap();
    let b = sample_slice(&capture, span);
    assert_eq!(a.capture, b);
    // A silent run spanning several blocks is regrouped into one logical run.
    let span = Span::new(1, 209).unwrap();
    let quiet = window::fetch(&mut archive, span, &LaneSelection::Names(vec!["quiet".into()]))
        .unwrap();
    assert_eq!(quiet.capture.lanes()[0].runs().len(), 1);
    assert_eq!(quiet.work.frames, 3);
}

fn sample_slice(capture: &channel::Capture, span: Span) -> channel::Capture {
    let selected: Vec<usize> = (0..capture.schema().names().len()).collect();
    capture.slice(span, &selected).unwrap()
}

#[test]
fn legacy_wfb1_archives_still_decode() {
    let legacy = include_bytes!("../fixtures/legacy-rack-wfb1.archive");
    let mut old = Archive::read(Cursor::new(&legacy[..])).unwrap();
    let fresh = archive(5);
    let mut new = Archive::read(Cursor::new(fresh)).unwrap();
    let span = sample().span();
    let left = window::fetch(&mut old, span, &LaneSelection::All).unwrap();
    let right = window::fetch(&mut new, span, &LaneSelection::All).unwrap();
    assert_eq!(left.capture, right.capture);
    assert_eq!(left.capture, sample());
    // Narrow windows still work on the legacy layout, by reconstructing the
    // checkpoint table from the payload.
    let narrow = Span::new(103, 109).unwrap();
    assert_eq!(
        window::fetch(&mut old, narrow, &LaneSelection::All).unwrap().capture,
        sample_slice(&sample(), narrow)
    );
    let strict = audit::compare(&mut old, &mut new, span, &LaneSelection::All).unwrap();
    assert!(strict.first.is_none());
}
