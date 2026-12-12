//! Rise-anchored pulse reconstruction for narrow windows (S07 scenario).
//!
//! A narrow window often contains only a high fragment of a trigger pulse.
//! These tests pin down the requested behaviour:
//!
//! * a pulse is attributed to a window only when its rising edge lies in the
//!   half-open window;
//! * the reported duration uses the real rising and falling positions, which
//!   may lie outside the window;
//! * missing falling edges due to masking or capture end are reported as
//!   unconfirmed closure;
//! * the outside-window verification budget is bounded and hitting it is
//!   reported explicitly, both in the library report and on the CLI.

use std::fs;
use std::io::{BufReader, Cursor};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use wavefoundry::channel::{self, Span};
use wavefoundry::encoder::{self, PackOptions, Seal};
use wavefoundry::index::Archive;
use wavefoundry::window::{self, LaneSelection, PulseQuery, PulseStatus};

static SEQ: AtomicU64 = AtomicU64::new(0);

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures").join(name)
}

fn rack_sample() -> channel::Capture {
    channel::parse(BufReader::new(&include_bytes!("../fixtures/valve-rack.wft")[..])).unwrap()
}

fn parse_text(text: &str) -> channel::Capture {
    channel::parse(Cursor::new(text.as_bytes())).unwrap()
}

fn pack_bytes(capture: &channel::Capture, block_ticks: u64) -> Vec<u8> {
    let mut bytes = Vec::new();
    encoder::pack(
        &mut bytes,
        capture,
        PackOptions { block_ticks, seal: Seal::Complete },
    )
    .unwrap();
    bytes
}

fn trigger_only() -> channel::Capture {
    let sample = rack_sample();
    sample.slice(sample.span(), &[1]).unwrap()
}

struct WorkDir {
    path: PathBuf,
}

impl WorkDir {
    fn new(label: &str) -> Self {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "wavefoundry-pulses-{label}-{}-{n}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }

    fn write(&self, name: &str, contents: &str) -> PathBuf {
        let path = self.join(name);
        fs::write(&path, contents).unwrap();
        path
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn bin() -> PathBuf {
    Path::new(env!("CARGO_BIN_EXE_wavefoundry")).to_path_buf()
}

fn run_cli(args: &[&str]) -> (i32, String, String) {
    let output = Command::new(bin())
        .args(args)
        .output()
        .expect("running wavefoundry binary");
    let code = output.status.code().unwrap_or(-1);
    (
        code,
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[test]
fn rising_edge_controls_membership_and_full_span_is_recovered() {
    let capture = trigger_only();

    // Narrow window 106..110 sees only the 108..110 high fragment, but the
    // real pulse runs 108..116 and is fully closed by the fall at 116.
    let pulses = window::reconstruct_pulses(&capture, Span::new(106, 110).unwrap(), 1, None).unwrap();
    assert_eq!(pulses.len(), 1);
    let pulse = &pulses[0];
    assert_eq!(pulse.lane, 0);
    assert_eq!(pulse.rise, 108);
    assert_eq!(pulse.fall, Some(116));
    assert_eq!(pulse.span, Span::new(108, 116).unwrap());
    assert_eq!(pulse.length, 8);
    assert_eq!(pulse.status, PulseStatus::Closed);
    assert!(pulse.status.is_closed());

    // Window 109..112 only overlaps the high tail; the rise at 108 is outside
    // the window, so the pulse is not attributed to it.
    let tail = window::reconstruct_pulses(&capture, Span::new(109, 112).unwrap(), 1, None).unwrap();
    assert!(tail.is_empty());

    // The pulse starting at the capture origin is attributed when the origin
    // tick is the (half-open) window start.
    let origin = window::reconstruct_pulses(&capture, Span::new(100, 105).unwrap(), 1, None).unwrap();
    assert_eq!(origin.len(), 1);
    assert_eq!(origin[0].rise, 100);
    assert_eq!(origin[0].fall, Some(104));
    assert_eq!(origin[0].length, 4);
}

#[test]
fn outside_budget_closes_pulse_or_flags_the_cap() {
    let capture = trigger_only();
    let window = Span::new(106, 110).unwrap();

    // Seven outside ticks reach the falling edge at 116 (evidence ends 117).
    let closed = window::reconstruct_pulses(&capture, window, 1, Some(7)).unwrap();
    assert_eq!(closed.len(), 1);
    assert_eq!(closed[0].status, PulseStatus::Closed);
    assert_eq!(closed[0].fall, Some(116));

    // Six outside ticks verify [110, 116): the fall at 116 is not observed.
    let limited = window::reconstruct_pulses(&capture, window, 1, Some(6)).unwrap();
    assert_eq!(limited.len(), 1);
    assert_eq!(limited[0].status, PulseStatus::BudgetLimit);
    assert_eq!(limited[0].fall, None);
    assert_eq!(limited[0].span, Span::new(108, 116).unwrap());
    assert_eq!(limited[0].length, 8);

    // A zero budget only uses the window itself: the visible fragment is the
    // reported interval and the cap binds immediately.
    let zero = window::reconstruct_pulses(&capture, window, 1, Some(0)).unwrap();
    assert_eq!(zero.len(), 1);
    assert_eq!(zero[0].status, PulseStatus::BudgetLimit);
    assert_eq!(zero[0].span, Span::new(108, 110).unwrap());
    assert_eq!(zero[0].length, 2);

    assert!(PulseQuery::new(0, None).is_err());
}

const SEAM_WFT: &str = "\
WFT1 seam-case 1000 0 32
lane sig
run 4 0
run 8 1
run 4 x
run 8 0
run 8 1
";

#[test]
fn masking_and_capture_end_are_unconfirmed_closure() {
    let capture = parse_text(SEAM_WFT);

    // Rise at 4 inside 4..10; High 4..12 is followed by Masked at 12.
    let masked = window::reconstruct_pulses(&capture, Span::new(4, 10).unwrap(), 1, None).unwrap();
    assert_eq!(masked.len(), 1);
    assert_eq!(masked[0].status, PulseStatus::MaskedUnconfirmed);
    assert_eq!(masked[0].fall, None);
    assert_eq!(masked[0].span, Span::new(4, 12).unwrap());

    // The final High run reaches the capture end at 32 with no fall.
    let ended = window::reconstruct_pulses(&capture, Span::new(24, 32).unwrap(), 1, None).unwrap();
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].status, PulseStatus::CaptureEndUnconfirmed);
    assert_eq!(ended[0].span, Span::new(24, 32).unwrap());

    // Budget stopping exactly at the mask boundary is a limit, not a mask.
    let capped = window::reconstruct_pulses(&capture, Span::new(4, 10).unwrap(), 1, Some(2)).unwrap();
    assert_eq!(capped[0].status, PulseStatus::BudgetLimit);

    // A budget large enough to reach the mask classifies masking instead.
    let seen_mask = window::reconstruct_pulses(&capture, Span::new(4, 10).unwrap(), 1, Some(3)).unwrap();
    assert_eq!(seen_mask[0].status, PulseStatus::MaskedUnconfirmed);
}

#[test]
fn minimum_filters_by_observed_high_duration() {
    let capture = parse_text(
        "\
WFT1 min-case 100 0 20
lane sig
run 8 0
run 2 1
run 10 0
",
    );
    let window = Span::new(8, 12).unwrap();
    assert!(window::reconstruct_pulses(&capture, window, 3, None).unwrap().is_empty());
    let kept = window::reconstruct_pulses(&capture, window, 2, None).unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].status, PulseStatus::Closed);
    assert_eq!(kept[0].length, 2);
}

#[test]
fn archive_query_recovers_across_frames_and_reports_limit() {
    let bytes = pack_bytes(&rack_sample(), 8);
    let mut archive = Archive::read(Cursor::new(bytes)).unwrap();
    let report = window::pulses(
        &mut archive,
        Span::new(106, 110).unwrap(),
        &LaneSelection::Names(vec!["trigger".into()]),
        PulseQuery::default(),
    )
    .unwrap();
    assert_eq!(report.names, vec!["trigger".to_owned()]);
    assert_eq!(report.window, Span::new(106, 110).unwrap());
    assert_eq!(report.verified, Span::new(106, 124).unwrap());
    assert_eq!(report.capture_end, 124);
    assert!(!report.limit_reached);
    assert_eq!(report.pulses.len(), 1);
    assert_eq!(report.pulses[0].span, Span::new(108, 116).unwrap());
    assert_eq!(report.work.frames, 3);

    let mut archive = Archive::read(Cursor::new(pack_bytes(&rack_sample(), 8))).unwrap();
    let capped = window::pulses(
        &mut archive,
        Span::new(106, 110).unwrap(),
        &LaneSelection::Names(vec!["trigger".into()]),
        PulseQuery::new(1, Some(6)).unwrap(),
    )
    .unwrap();
    assert!(capped.limit_reached);
    assert_eq!(capped.verified, Span::new(106, 116).unwrap());
    assert_eq!(capped.outside_limit, Some(6));
    assert_eq!(capped.pulses[0].status, PulseStatus::BudgetLimit);
    // Blocks 0 and 1 are touched (the block containing the window start and
    // the block containing the horizon), plus the preceding seam block.
    assert_eq!(capped.work.frames, 2);
}

#[test]
fn block_aligned_window_start_uses_true_rise_from_previous_block() {
    // Blocks are 8 ticks. Window 8..12 starts exactly on a block seam; the
    // pulse's true rise is at 4 in the preceding block and must exclude it.
    let bytes = pack_bytes(&parse_text(SEAM_WFT), 8);
    let mut archive = Archive::read(Cursor::new(bytes)).unwrap();
    let report = window::pulses(
        &mut archive,
        Span::new(8, 12).unwrap(),
        &LaneSelection::Names(vec!["sig".into()]),
        PulseQuery::default(),
    )
    .unwrap();
    assert!(report.pulses.is_empty(), "seam-crossing tail must not be attributed");

    let mut archive = Archive::read(Cursor::new(pack_bytes(&parse_text(SEAM_WFT), 8))).unwrap();
    let masked = window::pulses(
        &mut archive,
        Span::new(4, 10).unwrap(),
        &LaneSelection::Names(vec!["sig".into()]),
        PulseQuery::default(),
    )
    .unwrap();
    assert_eq!(masked.pulses.len(), 1);
    assert_eq!(masked.pulses[0].status, PulseStatus::MaskedUnconfirmed);
}

#[test]
fn cli_pulses_reconstruct_full_duration_membership_and_limit() {
    let dir = WorkDir::new("cli-rack");
    let rack = dir.join("rack.wfv");
    let (code, _out, err) = run_cli(&[
        "pack",
        fixture("valve-rack.wft").to_str().unwrap(),
        rack.to_str().unwrap(),
        "--block",
        "8",
    ]);
    assert_eq!(code, 0, "pack failed: {err}");
    let rack = rack.to_str().unwrap();

    let (code, out, err) = run_cli(&["pulses", rack, "106", "110", "--lanes", "trigger"]);
    assert_eq!(code, 0, "pulses failed: {err}\n{out}");
    assert!(
        out.contains("pulse lane=trigger span=108..116 length=8 rise=108 fall=116 status=closed closure=closed closed=true reason=- quality=complete"),
        "unexpected output:\n{out}"
    );
    assert!(out.contains("pulse_summary window=106..110 verified=106..124 outside=- pulses=1 closed=1 unconfirmed=0 limited=0"));
    assert!(out.contains("work frames=3"));
    assert!(!out.contains("pulse_limit"));

    // Rise before the window -> no attributed pulse.
    let (code, out, err) = run_cli(&["pulses", rack, "109", "112", "--lanes", "trigger"]);
    assert_eq!(code, 0, "{err}\n{out}");
    assert!(!out.contains("pulse lane="), "tail must not be reported:\n{out}");
    assert!(out.contains("pulse_summary window=109..112"));
    assert!(out.contains("pulses=0"));

    // Budget cap hit: explicit per-pulse state and a dedicated limit line.
    let (code, out, err) = run_cli(&[
        "pulses", rack, "106", "110", "--lanes", "trigger", "--outside", "6",
    ]);
    assert_eq!(code, 0, "{err}\n{out}");
    assert!(out.contains("span=108..116 length=8 rise=108 fall=- status=unconfirmed closure=open closed=false reason=outside-limit quality=outside-limit"));
    assert!(out.contains(
        "pulse_limit window=106..110 outside=6 verified_end=116 capture_end=124 limited=1"
    ));
    assert!(out.contains("limited=1"));

    // Alias flag name reaches the same budget and closes the pulse.
    let (code, out, err) = run_cli(&[
        "pulses", rack, "106", "110", "--lanes", "trigger", "--lookahead", "7",
    ]);
    assert_eq!(code, 0, "{err}\n{out}");
    assert!(out.contains("fall=116 status=closed"));

    // Command alias works and keeps the canonical line vocabulary.
    let (code, out, err) = run_cli(&["trigger", rack, "106", "110", "--lanes", "trigger", "--outside", "7"]);
    assert_eq!(code, 0, "trigger alias failed: {err}\n{out}");
    assert!(out.contains("pulse lane=trigger"));

    // Invalid budget and zero minimum are usage errors with exit code 2.
    let (code, _out, err) = run_cli(&["pulses", rack, "106", "110", "--outside", "abc"]);
    assert_eq!(code, 2);
    assert!(err.contains("integer"), "stderr={err}");
    let (code, _out, err) = run_cli(&["pulses", rack, "106", "110", "--minimum", "0"]);
    assert_eq!(code, 2);
    assert!(err.contains("minimum pulse length"), "stderr={err}");
}

#[test]
fn cli_pulses_reports_masked_and_capture_end_unconfirmed() {
    let dir = WorkDir::new("cli-edge");
    let text = dir.write("seam.wft", SEAM_WFT);
    let archive = dir.join("seam.wfv");
    let (code, _out, err) = run_cli(&[
        "pack",
        text.to_str().unwrap(),
        archive.to_str().unwrap(),
        "--block",
        "8",
    ]);
    assert_eq!(code, 0, "pack failed: {err}");
    let archive = archive.to_str().unwrap();

    let (code, out, err) = run_cli(&["pulses", archive, "4", "10", "--lanes", "sig"]);
    assert_eq!(code, 0, "{err}\n{out}");
    assert!(out.contains("pulse lane=sig span=4..12 length=8 rise=4 fall=-"));
    assert!(out.contains("status=unconfirmed closure=open closed=false reason=masked quality=masked-boundary"));

    let (code, out, err) = run_cli(&["pulses", archive, "24", "32", "--lanes", "sig"]);
    assert_eq!(code, 0, "{err}\n{out}");
    assert!(out.contains("reason=capture-end"));
}

#[test]
fn cli_pulses_defaults_to_all_lanes_and_keeps_work_row() {
    let dir = WorkDir::new("cli-all");
    let rack = dir.join("rack.wfv");
    let (code, _out, err) = run_cli(&[
        "pack",
        fixture("valve-rack.wft").to_str().unwrap(),
        rack.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "pack failed: {err}");
    let (code, out, err) = run_cli(&["pulses", rack.to_str().unwrap(), "103", "118"]);
    assert_eq!(code, 0, "{err}\n{out}");
    assert!(out.contains("pulse lane=source"));
    assert!(out.contains("pulse lane=trigger"));
    assert!(out.lines().last().unwrap_or("").starts_with("work "));
}
