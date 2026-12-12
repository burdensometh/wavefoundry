use std::io::{BufReader, Cursor};
use wavefoundry::audit::{self, PrefixState};
use wavefoundry::bitstream;
use wavefoundry::channel::{self, Span, State};
use wavefoundry::encoder::{self, Header, PackOptions, Seal};
use wavefoundry::index::{self, Archive};
use wavefoundry::window::{self, CombineMode, GateOptions, LaneSelection, Strobe};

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
