//! End-to-end coverage for the interrupted-recording recovery and handoff
//! workflow described by the S01 scenario:
//!
//! * query already-verified absolute tick ranges directly from the original;
//! * window queries name the exact missing segment when they cross the stop;
//! * publish a normally reopenable sealed edition containing only the
//!   contiguous complete prefix, preserving lanes, clock and absolute ticks;
//! * refuse delivery when the first frame is incomplete;
//! * never modify the original recording.

use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use wavefoundry::channel::{self, Span};
use wavefoundry::encoder::{self, PackOptions, PublishMode, Seal};
use wavefoundry::handoff;
use wavefoundry::index::{scan_prefix, Archive, PrefixIssue};
use wavefoundry::window::LaneSelection;

static SEQ: AtomicU64 = AtomicU64::new(0);

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures").join(name)
}

fn sample() -> channel::Capture {
    channel::parse(std::io::BufReader::new(
        &include_bytes!("../fixtures/valve-rack.wft")[..],
    ))
    .unwrap()
}

struct WorkDir {
    path: PathBuf,
}

impl WorkDir {
    fn new(label: &str) -> Self {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "wavefoundry-handoff-{label}-{}-{n}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn write_sealed_rack(dir: &WorkDir, name: &str, block_ticks: u64) -> PathBuf {
    let path = dir.join(name);
    encoder::publish(&path, PublishMode::CreateNew, |out| {
        encoder::pack(
            out,
            &sample(),
            PackOptions { block_ticks, seal: Seal::Complete },
        )
    })
    .unwrap();
    path
}

/// Produce an interrupted recording exactly like `record --prefix N`: the
/// header declares the full planned span while only `prefix` complete frames
/// were flushed and no directory was written.
fn write_stopped(dir: &WorkDir, name: &str, prefix_frames: u32, block_ticks: u64) -> PathBuf {
    let sealed = write_sealed_rack(dir, "source.wfv", block_ticks);
    let mut source = Archive::open(&sealed).unwrap();
    let output = dir.join(name);
    encoder::replay(
        &mut source,
        sample().span(),
        &LaneSelection::All,
        &output,
        block_ticks,
        Some(prefix_frames),
        encoder::RecordingPolicy { flush_every: 1 },
    )
    .unwrap();
    output
}

fn header_length(bytes: &[u8]) -> usize {
    assert_eq!(&bytes[..4], b"WFV1");
    u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize
}

#[test]
fn inventory_lists_verified_absolute_ranges_and_missing_tail() {
    let dir = WorkDir::new("inventory");
    let stopped = write_stopped(&dir, "stopped.wfv", 2, 8);

    let inventory = handoff::inventory_of(&stopped).unwrap();
    assert_eq!(inventory.frame_count(), 2);
    assert_eq!(inventory.header.span(), Span::new(100, 124).unwrap());
    assert_eq!(inventory.header.block_ticks(), 8);
    assert_eq!(inventory.verified_span(), Some(Span::new(100, 116).unwrap()));
    assert_eq!(
        inventory.blocks.iter().map(|b| b.span).collect::<Vec<_>>(),
        vec![Span::new(100, 108).unwrap(), Span::new(108, 116).unwrap()]
    );
    assert_eq!(inventory.blocks[0].offset, 68);
    assert_eq!(inventory.missing_ranges(), vec![Span::new(116, 124).unwrap()]);
    assert!(matches!(
        inventory.issue,
        PrefixIssue::MissingFrame { number: 2, .. }
    ));

    // The legacy scanner view stays compatible.
    let report = scan_prefix(Cursor::new(fs::read(&stopped).unwrap())).unwrap();
    assert_eq!(report.frames, 2);
    assert_eq!(report.covered_end, 116);
}

#[test]
fn prefix_window_returns_verified_trace_and_exact_missing_segment() {
    let dir = WorkDir::new("prefix-window");
    let stopped = write_stopped(&dir, "stopped.wfv", 2, 8);
    let bytes = fs::read(&stopped).unwrap();
    let mut reader = Cursor::new(bytes);

    // Window crossing the stop: logical trace is clipped at 116 and the
    // missing intersection 116..118 is reported.
    let crossing = handoff::fetch_prefix(
        &mut reader,
        Span::new(103, 118).unwrap(),
        &LaneSelection::Names(vec!["trigger".into(), "source".into()]),
    )
    .unwrap();
    let capture = crossing.capture.as_ref().unwrap();
    assert_eq!(capture.span(), Span::new(103, 116).unwrap());
    assert_eq!(
        capture,
        &sample().slice(Span::new(103, 116).unwrap(), &[1, 0]).unwrap()
    );
    assert_eq!(crossing.missing, vec![Span::new(116, 118).unwrap()]);
    assert_eq!(crossing.missing_blocks, vec![(2, Span::new(116, 124).unwrap())]);
    assert!(crossing.work.frames >= 2);

    // Window fully inside the verified prefix: no missing segment.
    let mut reader = Cursor::new(fs::read(&stopped).unwrap());
    let inside = handoff::fetch_prefix(
        &mut reader,
        Span::new(103, 115).unwrap(),
        &LaneSelection::All,
    )
    .unwrap();
    assert_eq!(inside.missing, Vec::<Span>::new());
    assert_eq!(
        inside.capture.as_ref().unwrap(),
        &sample().slice(Span::new(103, 115).unwrap(), &[0, 1]).unwrap()
    );

    // Window entirely in the unwritten tail: no capture, precise gap.
    let mut reader = Cursor::new(fs::read(&stopped).unwrap());
    let tail = handoff::fetch_prefix(
        &mut reader,
        Span::new(118, 124).unwrap(),
        &LaneSelection::All,
    )
    .unwrap();
    assert!(tail.capture.is_none());
    assert_eq!(tail.verified, None);
    assert_eq!(tail.missing, vec![Span::new(118, 124).unwrap()]);

    // A window outside the planned header is rejected, not silently clipped.
    let mut reader = Cursor::new(fs::read(&stopped).unwrap());
    assert!(handoff::fetch_prefix(
        &mut reader,
        Span::new(124, 130).unwrap(),
        &LaneSelection::All
    )
    .is_err());
}

#[test]
fn handoff_publishes_reopenable_sealed_prefix_preserving_schema_clock_ticks() {
    let dir = WorkDir::new("handoff");
    let stopped = write_stopped(&dir, "stopped.wfv", 2, 8);
    let original_bytes = fs::read(&stopped).unwrap();
    let output = dir.join("handoff.wfv");

    let report =
        handoff::handoff_archive(&stopped, &output, PublishMode::CreateNew).unwrap();
    assert_eq!(report.frames, 2);
    assert_eq!(report.verified_span, Span::new(100, 116).unwrap());
    assert_eq!(report.intended_span, Span::new(100, 124).unwrap());
    assert_eq!(report.missing, vec![Span::new(116, 124).unwrap()]);
    assert!(output.exists());

    // The original scene file is untouched.
    assert_eq!(fs::read(&stopped).unwrap(), original_bytes);

    // The delivery is an ordinary sealed archive every existing reader opens.
    let mut archive = Archive::open(&output).unwrap();
    let header = archive.header();
    assert_eq!(header.span(), Span::new(100, 116).unwrap());
    assert_eq!(header.block_ticks(), 8);
    assert_eq!(header.block_count(), 2);
    let schema = header.schema();
    assert_eq!(schema.identity(), "rack-a");
    assert_eq!(schema.clock().hz(), 600);
    assert_eq!(schema.names(), &["source".to_owned(), "trigger".to_owned()]);

    let verified = wavefoundry::audit::integrity(&mut archive).unwrap();
    assert_eq!(verified.span, Span::new(100, 116).unwrap());
    assert_eq!(verified.block_count, 2);

    let window = wavefoundry::window::fetch(
        &mut archive,
        Span::new(100, 116).unwrap(),
        &LaneSelection::All,
    )
    .unwrap();
    assert_eq!(
        window.capture,
        sample().slice(Span::new(100, 116).unwrap(), &[0, 1]).unwrap()
    );

    match wavefoundry::audit::verify_prefix(&output).unwrap() {
        wavefoundry::audit::PrefixState::Sealed { frames, covered_end, .. } => {
            assert_eq!(frames, 2);
            assert_eq!(covered_end, 116);
        }
        other => panic!("expected sealed handoff, got {other:?}"),
    }

    // The delivered frames are the exact verified original frame bytes.
    let delivered = fs::read(&output).unwrap();
    for block in &report.blocks {
        let start = block.offset as usize;
        let frame = &original_bytes[start..start + block.length as usize];
        assert!(delivered.windows(frame.len()).any(|window| window == frame));
    }
}

#[test]
fn handoff_refuses_without_delivery_when_first_frame_incomplete() {
    let dir = WorkDir::new("refuse");
    let sealed = write_sealed_rack(&dir, "full.wfv", 8);
    let full = fs::read(&sealed).unwrap();
    let header_len = header_length(&full);
    let frame0_len =
        u32::from_le_bytes([full[header_len + 4], full[header_len + 5], full[header_len + 6], full[header_len + 7]])
            as usize;

    // Header complete but block zero entirely absent.
    let header_only = dir.join("header-only.wfv");
    fs::write(&header_only, &full[..header_len]).unwrap();
    let out = dir.join("out-header.wfv");
    assert!(handoff::handoff_archive(&header_only, &out, PublishMode::CreateNew).is_err());
    assert!(!out.exists());

    // Block zero partially flushed.
    let partial_first = dir.join("partial-first.wfv");
    fs::write(&partial_first, &full[..header_len + frame0_len / 2]).unwrap();
    let out = dir.join("out-partial.wfv");
    let error =
        handoff::handoff_archive(&partial_first, &out, PublishMode::CreateNew).unwrap_err();
    assert!(error.to_string().contains("first frame"), "{error}");
    assert!(!out.exists());

    // Only a few bytes of the frame fixed header.
    let tiny = dir.join("tiny.wfv");
    fs::write(&tiny, &full[..header_len + 3]).unwrap();
    let out = dir.join("out-tiny.wfv");
    assert!(handoff::handoff_archive(&tiny, &out, PublishMode::CreateNew).is_err());
    assert!(!out.exists());
}

#[test]
fn handoff_from_half_flushed_last_frame_keeps_contiguous_prefix() {
    let dir = WorkDir::new("partial-last");
    let sealed = write_sealed_rack(&dir, "full.wfv", 8);
    let full = fs::read(&sealed).unwrap();
    let indexed = Archive::read(Cursor::new(full.clone())).unwrap();
    let entry = indexed.entry(2).unwrap();
    let cut = (entry.offset() + u64::from(entry.length() / 2)) as usize;
    let partial = dir.join("partial-last.wfv");
    fs::write(&partial, &full[..cut]).unwrap();

    let inventory = handoff::inventory_of(&partial).unwrap();
    assert_eq!(inventory.frame_count(), 2);
    assert!(matches!(
        inventory.issue,
        PrefixIssue::PartialFrame { number: 2, .. }
    ));

    let output = dir.join("handoff.wfv");
    let report = handoff::handoff_archive(&partial, &output, PublishMode::CreateNew).unwrap();
    assert_eq!(report.frames, 2);
    assert_eq!(report.verified_span, Span::new(100, 116).unwrap());
    Archive::open(&output).unwrap();
    wavefoundry::audit::integrity(&mut Archive::open(&output).unwrap()).unwrap();
}

#[test]
fn handoff_of_all_frames_without_directory_is_canonical_layout() {
    let dir = WorkDir::new("all-frames");
    let no_dir = write_stopped(&dir, "all-nodir.wfv", 3, 8);
    let output = dir.join("canonical.wfv");
    let report = handoff::handoff_archive(&no_dir, &output, PublishMode::CreateNew).unwrap();
    assert_eq!(report.frames, 3);
    assert_eq!(report.verified_span, Span::new(100, 124).unwrap());
    assert!(report.missing.is_empty());

    let mut canonical = Vec::new();
    encoder::pack(
        &mut canonical,
        &sample(),
        PackOptions { block_ticks: 8, seal: Seal::Complete },
    )
    .unwrap();
    assert_eq!(fs::read(&output).unwrap(), canonical);
}

#[test]
fn handoff_rejects_writing_over_the_original_even_with_replace() {
    let dir = WorkDir::new("guard");
    let stopped = write_stopped(&dir, "stopped.wfv", 2, 8);
    let before = fs::read(&stopped).unwrap();

    let error = handoff::handoff_archive(&stopped, &stopped, PublishMode::CreateNew).unwrap_err();
    assert!(matches!(
        error,
        wavefoundry::Error::Conflict(_)
    ), "expected conflict, got {error:?}");
    let error = handoff::handoff_archive(&stopped, &stopped, PublishMode::Replace).unwrap_err();
    assert!(matches!(error, wavefoundry::Error::Conflict(_)));
    assert_eq!(fs::read(&stopped).unwrap(), before);
}

#[test]
fn recovery_aliases_and_root_reexports_resolve() {
    let dir = WorkDir::new("aliases");
    let stopped = write_stopped(&dir, "stopped.wfv", 2, 8);

    // The recovery module exposes the same surface.
    let inventory = wavefoundry::recovery::inventory_of(&stopped).unwrap();
    assert_eq!(inventory.frame_count(), 2);
    let via_recovery = dir.join("recovery.wfv");
    wavefoundry::recovery::handoff_archive(&stopped, &via_recovery, PublishMode::CreateNew).unwrap();
    Archive::open(&via_recovery).unwrap();

    // Crate-root re-exports and the recover/seal_prefix aliases work too.
    let via_root = dir.join("root-recover.wfv");
    wavefoundry::recover(&stopped, &via_root, PublishMode::CreateNew).unwrap();
    Archive::open(&via_root).unwrap();
    let via_seal_alias = dir.join("seal-prefix.wfv");
    wavefoundry::seal_prefix(&stopped, &via_seal_alias, PublishMode::CreateNew).unwrap();
    Archive::open(&via_seal_alias).unwrap();

    // Compatibility paths through the audit and index module trees.
    let via_audit_module = dir.join("audit-module.wfv");
    wavefoundry::audit::handoff::handoff_archive(
        &stopped,
        &via_audit_module,
        PublishMode::CreateNew,
    )
    .unwrap();
    Archive::open(&via_audit_module).unwrap();
    assert_eq!(wavefoundry::index::handoff::inventory_of(&stopped).unwrap().frame_count(), 2);
    assert!(wavefoundry::audit::handoff::inventory_of(&stopped).is_ok());

    let mut reader = Cursor::new(fs::read(&stopped).unwrap());
    let window = wavefoundry::window::fetch_prefix(
        &mut reader,
        Span::new(100, 116).unwrap(),
        &LaneSelection::All,
    )
    .unwrap();
    assert!(window.capture.is_some());
}

fn bin() -> PathBuf {
    Path::new(env!("CARGO_BIN_EXE_wavefoundry")).to_path_buf()
}

fn run_cli(args: &[&str]) -> (i32, String, String) {
    let output = Command::new(bin())
        .args(args)
        .output()
        .expect("run wavefoundry binary");
    let code = output.status.code().unwrap_or(-1);
    (
        code,
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[test]
fn cli_prefix_query_handoff_and_reopen_workflow() {
    let dir = WorkDir::new("cli");
    let rack = dir.join("rack.wfv");
    let (code, _out, err) = run_cli(&[
        "pack",
        fixture("valve-rack.wft").to_str().unwrap(),
        rack.to_str().unwrap(),
        "--block",
        "8",
    ]);
    assert_eq!(code, 0, "pack failed: {err}");

    let stopped = dir.join("stopped.wfv");
    let (code, _, err) = run_cli(&[
        "record",
        rack.to_str().unwrap(),
        "100",
        "124",
        stopped.to_str().unwrap(),
        "--block",
        "8",
        "--prefix",
        "2",
    ]);
    assert_eq!(code, 0, "record failed: {err}");
    let original_before = fs::read(&stopped).unwrap();

    // Inventory query directly from the original: exit 7 like `scan`.
    let (code, out, err) = run_cli(&["prefix", stopped.to_str().unwrap()]);
    assert_eq!(code, 7, "prefix inventory: {err}\n{out}");
    assert!(out.contains("sealed=false frames=2"));
    assert!(out.contains("verified=100..116"));
    assert!(out.contains("intended=100..124"));
    assert!(out.contains("block id=0 span=100..108"));
    assert!(out.contains("block id=1 span=108..116"));
    assert!(out.contains("missing span=116..124 blocks=2"));

    // Window query crossing the incomplete region names the missing segment.
    let (code, out, err) = run_cli(&[
        "prefix",
        stopped.to_str().unwrap(),
        "103",
        "118",
        "--lanes",
        "source,trigger",
    ]);
    assert_eq!(code, 7, "prefix window: {err}\n{out}");
    assert!(out.contains("coverage requested=103..118 verified=103..116"));
    assert!(out.contains("run lane=source span=104..116 state=1"));
    assert!(out.contains("missing span=116..118"));

    // The established `window` command also serves the unsealed original.
    let (code, out, err) = run_cli(&[
        "window",
        stopped.to_str().unwrap(),
        "103",
        "118",
        "--lanes",
        "source,trigger",
    ]);
    assert_eq!(code, 7, "window fallback: {err}\n{out}");
    assert!(out.contains("window capture=rack-a clock=600 span=103..116"));
    assert!(out.contains("missing span=116..118"));

    // Deliver the sealed handoff edition.
    let handoff = dir.join("handoff.wfv");
    let (code, out, err) = run_cli(&[
        "handoff",
        stopped.to_str().unwrap(),
        handoff.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "handoff failed: {err}\n{out}");
    assert!(out.contains("handoff "));
    assert!(out.contains("frames=2"));
    assert!(out.contains("verified=100..116"));
    assert!(out.contains("pack sealed=true blocks=2 bytes="));

    // The delivery reopens with the ordinary commands and keeps the range.
    let (code, out, err) = run_cli(&["verify", handoff.to_str().unwrap()]);
    assert_eq!(code, 0, "verify: {err}");
    assert!(out.contains("verified span=100..116 blocks=2"));
    let (code, out, err) = run_cli(&["inspect", handoff.to_str().unwrap()]);
    assert_eq!(code, 0, "inspect: {err}");
    assert!(out.contains("identity=rack-a clock=600 span=100..116 block=8 blocks=2"));
    let (code, out, err) = run_cli(&[
        "window",
        handoff.to_str().unwrap(),
        "103",
        "116",
        "--lanes",
        "source,trigger",
    ]);
    assert_eq!(code, 0, "handoff window: {err}");
    assert!(out.contains("run lane=trigger span=108..116 state=1"));

    // Alias command names reach the same implementation.
    let (code, _, _) = run_cli(&["ranges", stopped.to_str().unwrap()]);
    assert_eq!(code, 7);
    let alias = dir.join("alias-seal.wfv");
    let (code, _, err) = run_cli(&["seal", stopped.to_str().unwrap(), alias.to_str().unwrap()]);
    assert_eq!(code, 0, "seal alias: {err}");
    assert!(Archive::open(&alias).is_ok());

    // The original is still byte-for-byte the scene file.
    assert_eq!(fs::read(&stopped).unwrap(), original_before);
}

#[test]
fn cli_handoff_first_frame_incomplete_delivers_nothing_and_keeps_original() {
    let dir = WorkDir::new("cli-refuse");
    let rack = dir.join("rack.wfv");
    let (code, _out, err) = run_cli(&[
        "pack",
        fixture("valve-rack.wft").to_str().unwrap(),
        rack.to_str().unwrap(),
        "--block",
        "8",
    ]);
    assert_eq!(code, 0, "{err}");
    let full = fs::read(&rack).unwrap();
    let header_len = header_length(&full);
    let bad = dir.join("first-bad.wfv");
    fs::write(&bad, &full[..header_len]).unwrap();
    let bad_before = fs::read(&bad).unwrap();

    let out = dir.join("must-not-exist.wfv");
    let (code, _, err) = run_cli(&[
        "handoff",
        bad.to_str().unwrap(),
        out.to_str().unwrap(),
    ]);
    assert_ne!(code, 0, "expected refusal, stderr={err}");
    assert!(err.contains("first frame"), "unexpected stderr: {err}");
    assert!(!out.exists(), "handoff must not create the destination");
    assert_eq!(fs::read(&bad).unwrap(), bad_before);

    // Pointing the output at the original is rejected even with --replace.
    let (code, _, err) = run_cli(&[
        "handoff",
        bad.to_str().unwrap(),
        bad.to_str().unwrap(),
        "--replace",
    ]);
    assert_eq!(code, 6, "same-file guard should exit 6: {err}");
    assert_eq!(fs::read(&bad).unwrap(), bad_before);
}

#[test]
fn cli_prefix_on_sealed_archive_exits_zero_and_lists_blocks() {
    let dir = WorkDir::new("cli-sealed");
    let rack = write_sealed_rack(&dir, "rack.wfv", 5);
    let (code, out, err) = run_cli(&["prefix", rack.to_str().unwrap()]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("sealed=true frames=5"));
    assert!(out.contains("block id=0 span=100..105"));
}

#[test]
fn cli_recover_dispatches_by_arity_and_handoff_defaults_output() {
    let dir = WorkDir::new("cli-recover");
    let rack = dir.join("rack.wfv");
    let (code, _out, err) = run_cli(&[
        "pack",
        fixture("valve-rack.wft").to_str().unwrap(),
        rack.to_str().unwrap(),
        "--block",
        "8",
    ]);
    assert_eq!(code, 0, "{err}");
    let stopped = dir.join("stopped.wfv");
    let (code, _, err) = run_cli(&[
        "record",
        rack.to_str().unwrap(),
        "100",
        "124",
        stopped.to_str().unwrap(),
        "--block",
        "8",
        "--prefix",
        "2",
    ]);
    assert_eq!(code, 0, "{err}");

    // One positional: query the verified prefix.
    let (code, out, err) = run_cli(&["recover", stopped.to_str().unwrap()]);
    assert_eq!(code, 7, "{err}\n{out}");
    assert!(out.contains("sealed=false frames=2"));

    // Three positionals: prefix window query.
    let (code, out, err) = run_cli(&[
        "recover",
        stopped.to_str().unwrap(),
        "103",
        "116",
    ]);
    assert_eq!(code, 7, "{err}\n{out}");
    assert!(out.contains("coverage requested=103..116 verified=103..116"));

    // Two positionals: deliver the sealed edition.
    let recovered = dir.join("recovered.wfv");
    let (code, out, err) = run_cli(&[
        "recover",
        stopped.to_str().unwrap(),
        recovered.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "{err}\n{out}");
    assert!(recovered.exists());
    Archive::open(&recovered).unwrap();

    // One-argument handoff writes beside the original with a derived name.
    let (code, out, err) = run_cli(&["handoff", stopped.to_str().unwrap()]);
    assert_eq!(code, 0, "{err}\n{out}");
    let default_output = dir.join("stopped.handoff.wfv");
    assert!(default_output.exists(), "expected default output at {default_output:?}");
    Archive::open(&default_output).unwrap();
}
