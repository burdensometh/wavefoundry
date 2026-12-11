//! Regression coverage for per-lane corruption isolation.
//!
//! The contract (task S02):
//!  1. A damaged payload of one lane inside a block must not prevent exporting
//!     the healthy lanes covering the same time period.
//!  2. A query returns a waveform only after block identity, block range and
//!     the selected lane's own checksum/bitstream integrity are confirmed.
//!  3. If a selected lane touches a bad block, the whole window is rejected;
//!     a partial window must never be returned as a complete result.
//!  4. Whole-archive verification still reports corruption on every lane.

use std::fs;
use std::io::Cursor;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use wavefoundry::audit::{self, PrefixState};
use wavefoundry::channel::{self, Span, State};
use wavefoundry::encoder::{self, Seal};
use wavefoundry::index::Archive;
use wavefoundry::window::{self, LaneSelection};

fn sample() -> channel::Capture {
    channel::parse(std::io::BufReader::new(
        &include_bytes!("../fixtures/valve-rack.wft")[..],
    ))
    .unwrap()
}

fn packed(block_ticks: u64) -> Vec<u8> {
    let mut bytes = Vec::new();
    encoder::pack(
        &mut bytes,
        &sample(),
        encoder::PackOptions { block_ticks, seal: Seal::Complete },
    )
    .unwrap();
    bytes
}

fn window_span() -> Span {
    Span::new(103, 118).unwrap()
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_path(label: &str, ext: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "wavefoundry-s02-{}-{label}-{n}.{ext}",
        std::process::id()
    ))
}

fn write_temp(label: &str, bytes: &[u8]) -> PathBuf {
    let path = temp_path(label, "wfv");
    fs::write(&path, bytes).unwrap();
    path
}

fn remove(path: &PathBuf) {
    let _ = fs::remove_file(path);
}

/// Absolute file offset of the first payload byte of `lane` in `block`.
fn lane_payload_start(bytes: &[u8], block: u32, lane: usize) -> usize {
    let mut probe = Archive::read(Cursor::new(bytes.to_vec())).unwrap();
    let entry = probe.entry(block).unwrap();
    let frame = probe.read_frame(block).unwrap();
    let range = frame.lanes()[lane].range();
    entry.offset() as usize + range.start
}

/// Absolute file offset of the closing frame CRC of `block`.
fn frame_crc_offset(bytes: &[u8], block: u32) -> usize {
    let probe = Archive::read(Cursor::new(bytes.to_vec())).unwrap();
    let entry = probe.entry(block).unwrap();
    entry.offset() as usize + entry.length() as usize - 4
}

fn corrupt_lane(bytes: &mut Vec<u8>, block: u32, lane: usize) {
    let offset = lane_payload_start(bytes, block, lane);
    bytes[offset] ^= 0x01;
}

fn corrupt_frame_crc(bytes: &mut Vec<u8>, block: u32) {
    let offset = frame_crc_offset(bytes, block);
    bytes[offset] ^= 0x01;
}

const SOURCE: &str = "source";
const TRIGGER: &str = "trigger";

#[test]
fn healthy_lane_is_exported_when_neighbor_payload_is_corrupt() {
    let mut bytes = packed(8);
    corrupt_lane(&mut bytes, 1, 0); // source payload, block 1

    let mut archive = Archive::read(Cursor::new(bytes)).unwrap();
    let selection = LaneSelection::Names(vec![TRIGGER.to_owned()]);
    let window = window::fetch(&mut archive, window_span(), &selection).unwrap();

    let expected = sample().slice(window_span(), &[1]).unwrap(); // trigger is lane 1
    assert_eq!(window.capture, expected);
    assert_eq!(window.work.frames, 3, "blocks 0..=2 each touched once");
    assert_eq!(window.capture.lanes()[0].state_at(115), Some(State::High));
    assert_eq!(window.capture.lanes()[0].state_at(116), Some(State::Low));
    assert_eq!(window.capture.lanes()[0].state_at(117), Some(State::Low));
}

#[test]
fn healthy_lane_export_matches_fixture_across_five_frame_seams() {
    // 5-tick blocks -> five frames across 103..121; corrupt source in block 2.
    let mut bytes = packed(5);
    corrupt_lane(&mut bytes, 2, 0);

    let span = Span::new(103, 121).unwrap();
    let mut archive = Archive::read(Cursor::new(bytes)).unwrap();
    let window = window::fetch(
        &mut archive,
        span,
        &LaneSelection::Names(vec![TRIGGER.to_owned()]),
    )
    .unwrap();
    assert_eq!(window.capture, sample().slice(span, &[1]).unwrap());
    assert_eq!(window.work.frames, 5);
}

#[test]
fn corrupted_selected_lane_rejects_the_entire_window() {
    let mut bytes = packed(8);
    corrupt_lane(&mut bytes, 1, 0);

    for selection in [
        LaneSelection::Names(vec![SOURCE.to_owned()]),
        LaneSelection::Names(vec![TRIGGER.to_owned(), SOURCE.to_owned()]),
        LaneSelection::All,
    ] {
        let mut archive = Archive::read(Cursor::new(bytes.clone())).unwrap();
        let error = window::fetch(&mut archive, window_span(), &selection)
            .expect_err("a window touching a corrupt selected lane must fail");
        assert_eq!(error.exit_code(), 4, "integrity/format errors map to exit 4");
        let message = error.to_string();
        assert!(message.contains("lane 0"), "message must name the lane: {message}");
        assert!(message.contains("checksum"), "message must identify the check: {message}");
    }
}

#[test]
fn corruption_of_either_lane_in_any_block_is_reported_by_verify() {
    for block in 0..3u32 {
        for lane in 0..2usize {
            let mut bytes = packed(8);
            corrupt_lane(&mut bytes, block, lane);
            let path = write_temp("verify", &bytes);

            let mut archive = Archive::read(Cursor::new(bytes.clone())).unwrap();
            let error = audit::integrity(&mut archive)
                .expect_err("whole-archive verify must reject the damaged lane");
            assert_eq!(error.exit_code(), 4);
            let message = error.to_string();
            assert!(
                message.contains(&format!("block {block}"))
                    && message.contains(&format!("lane {lane}")),
                "verify must locate block {block} lane {lane}; got: {message}"
            );
            assert!(message.contains("checksum"));

            let prefix = audit::verify_prefix(&path).unwrap();
            assert!(matches!(prefix, PrefixState::Prefix(_)));
            remove(&path);
        }
    }
}

#[test]
fn window_routed_away_from_bad_block_returns_the_corrupted_lane() {
    let mut bytes = packed(8);
    corrupt_lane(&mut bytes, 2, 0); // source, block 2 = 116..124

    // 100..108 routes only block 0: the damaged block is never touched.
    let span = Span::new(100, 108).unwrap();
    let mut archive = Archive::read(Cursor::new(bytes.clone())).unwrap();
    let window = window::fetch(
        &mut archive,
        span,
        &LaneSelection::Names(vec![SOURCE.to_owned()]),
    )
    .unwrap();
    assert_eq!(window.capture, sample().slice(span, &[0]).unwrap());
    assert_eq!(window.work.frames, 1);

    // 100..116 routes blocks 0 and 1, both intact for source.
    let span = Span::new(100, 116).unwrap();
    let mut archive = Archive::read(Cursor::new(bytes)).unwrap();
    let window = window::fetch(
        &mut archive,
        span,
        &LaneSelection::Names(vec![SOURCE.to_owned()]),
    )
    .unwrap();
    assert_eq!(window.capture, sample().slice(span, &[0]).unwrap());
    assert_eq!(window.work.frames, 2);
}

#[test]
fn frame_crc_only_damage_keeps_lane_queries_trustworthy_but_verify_fails() {
    let mut bytes = packed(8);
    corrupt_frame_crc(&mut bytes, 1);

    // Identity and range parse fine; every lane payload CRC and decode is good.
    let mut archive = Archive::read(Cursor::new(bytes.clone())).unwrap();
    let window = window::fetch(
        &mut archive,
        window_span(),
        &LaneSelection::Names(vec![TRIGGER.to_owned()]),
    )
    .unwrap();
    assert_eq!(window.capture, sample().slice(window_span(), &[1]).unwrap());

    let mut archive = Archive::read(Cursor::new(bytes.clone())).unwrap();
    let frame = archive.read_frame(1).unwrap();
    assert!(frame.check_frame_checksum().is_err());
    assert!(frame.verify().is_err());

    let mut archive = Archive::read(Cursor::new(bytes)).unwrap();
    let error = audit::integrity(&mut archive).unwrap_err();
    assert!(error.to_string().contains("frame 1 checksum mismatch"));
}

#[test]
fn clip_exports_healthy_lane_from_damaged_archive_and_output_verifies() {
    let mut bytes = packed(8);
    corrupt_lane(&mut bytes, 1, 0);
    let source_path = write_temp("clip-source", &bytes);
    let output_path = temp_path("clip-output", "wfv");

    {
        let mut archive = Archive::open(&source_path).unwrap();
        let (_report, work) = window::write_clip(
            &mut archive,
            window_span(),
            &LaneSelection::Names(vec![TRIGGER.to_owned()]),
            &output_path,
            3,
        )
        .unwrap();
        assert_eq!(work.frames, 3);
    }

    let mut clipped = Archive::open(&output_path).unwrap();
    let reopened = window::fetch(&mut clipped, window_span(), &LaneSelection::All).unwrap();
    assert_eq!(reopened.capture, sample().slice(window_span(), &[1]).unwrap());
    audit::integrity(&mut Archive::open(&output_path).unwrap()).unwrap();

    remove(&source_path);
    remove(&output_path);
}

fn run_cli(args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_wavefoundry"));
    command.args(args);
    command
}

#[test]
fn cli_execute_in_process_matches_binary_contract() {
    use std::ffi::OsString;

    let mut bytes = packed(8);
    corrupt_lane(&mut bytes, 1, 0);
    let path = write_temp("cli-inproc", &bytes);
    let path_s = path.to_str().unwrap();

    // Healthy selection through the in-process executor returns the report.
    let mut out = Vec::new();
    let code = wavefoundry::cli::execute(
        [
            OsString::from("window"),
            OsString::from(path_s),
            OsString::from("103"),
            OsString::from("118"),
            OsString::from("--lanes"),
            OsString::from(TRIGGER),
        ],
        &mut out,
    )
    .unwrap();
    assert_eq!(code, 0);
    let text = String::from_utf8(out).unwrap();
    assert!(text.contains("lanes=trigger"));

    // Bad selection is an Err with exit code 4 and no waveform output.
    let mut out = Vec::new();
    let error = wavefoundry::cli::execute(
        [
            OsString::from("window"),
            OsString::from(path_s),
            OsString::from("103"),
            OsString::from("118"),
            OsString::from("--lanes"),
            OsString::from(SOURCE),
        ],
        &mut out,
    )
    .unwrap_err();
    assert_eq!(error.exit_code(), 4);
    assert!(out.is_empty());
    assert!(error.to_string().contains("lane 0"));

    remove(&path);
}

#[test]
fn cli_window_exports_healthy_lane_and_rejects_bad_selection() {
    let mut source_bad = packed(8);
    corrupt_lane(&mut source_bad, 1, 0);
    let source_path = write_temp("cli-source", &source_bad);

    // Healthy lane export: success and the exact expected runs on stdout.
    let ok = run_cli(&[
        "window",
        source_path.to_str().unwrap(),
        "103",
        "118",
        "--lanes",
        TRIGGER,
    ])
    .output()
    .expect("wavefoundry binary runs");
    assert!(
        ok.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&ok.stdout),
        String::from_utf8_lossy(&ok.stderr)
    );
    let stdout = String::from_utf8_lossy(&ok.stdout);
    assert!(stdout.contains("window capture=rack-a clock=600 span=103..118 lanes=trigger"));
    assert!(stdout.contains("run lane=trigger span=108..116 state=1"));
    assert!(stdout.contains("work frames=3 bytes=180"));

    // Corrupted selected lane: exit 4, no waveform on stdout, lane named on stderr.
    let bad = run_cli(&[
        "window",
        source_path.to_str().unwrap(),
        "103",
        "118",
        "--lanes",
        SOURCE,
    ])
    .output()
    .expect("wavefoundry binary runs");
    assert_eq!(bad.status.code(), Some(4));
    assert!(bad.stdout.is_empty(), "a rejected window must emit no stdout");
    let stderr = String::from_utf8_lossy(&bad.stderr);
    assert!(stderr.contains("lane 0"), "{stderr}");
    assert!(stderr.contains("checksum"), "{stderr}");

    // Whole-archive verify names the damaged lane.
    let verified = run_cli(&["verify", source_path.to_str().unwrap()])
        .output()
        .expect("wavefoundry binary runs");
    assert_eq!(verified.status.code(), Some(4));
    let stderr = String::from_utf8_lossy(&verified.stderr);
    assert!(stderr.contains(SOURCE), "{stderr}");
    assert!(stderr.contains("lane 0"), "{stderr}");

    remove(&source_path);

    // Damage in the other lane is reported under its own name/index.
    let mut trigger_bad = packed(8);
    corrupt_lane(&mut trigger_bad, 1, 1);
    let trigger_path = write_temp("cli-trigger", &trigger_bad);
    let verified = run_cli(&["verify", trigger_path.to_str().unwrap()])
        .output()
        .expect("wavefoundry binary runs");
    assert_eq!(verified.status.code(), Some(4));
    let stderr = String::from_utf8_lossy(&verified.stderr);
    assert!(stderr.contains(TRIGGER) && stderr.contains("lane 1"), "{stderr}");
    remove(&trigger_path);
}
