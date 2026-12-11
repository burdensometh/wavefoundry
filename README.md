# WaveFoundry

WaveFoundry stores multichannel digital pulse captures in a lossless block container. The library supports incremental acquisition, random access to time windows, derived captures, and integrity checks. Each capture has its own absolute tick range, clock rate, identity, and ordered lane schema. A lane records low, high, or masked intervals. Masked samples indicate lost observation.

WaveFoundry uses the Rust standard library. A normal checkout can build, record, decode, and verify local captures as an ordinary user.

```sh
cargo build --release --locked --offline
sh scripts/demo.sh
cargo test --locked --offline
```

The demo records the sparse events in `fixtures/valve-rack.events` and independently packs the equivalent run capture. It compares the two physical layouts, queries a window, recuts a capture, scans a recording paused before its directory was written, and runs the `prefix`/`handoff` recovery flow including the first-frame refusal and original-file checksum check. The temporary output directory is printed so you can reopen the results. Set `WAVEFOUNDRY` to use a different build.

## Work with an archive

```sh
wf=target/release/wavefoundry
mkdir -p demo
"$wf" pack fixtures/valve-rack.wft demo/rack.wfv --block 8
"$wf" inspect demo/rack.wfv
"$wf" blocks demo/rack.wfv --limit 4
"$wf" lanes demo/rack.wfv 1
"$wf" window demo/rack.wfv 103 118 --lanes source,trigger
"$wf" edges demo/rack.wfv 103 118
"$wf" activity demo/rack.wfv 100 124 6
"$wf" profile demo/rack.wfv
```

- `inspect`, `blocks`, and `lanes` locate a capture, block, or independently encoded lane payload. `lanes` includes the actual byte range and encoded bit count.
- `window` reports both selected lanes and clipped logical runs. `state` queries a single tick. `edges` reports changes between samples inside the requested window. `weave` returns intervals with a constant combined state. `pulses` reports high fragments observed inside a window. `episodes` gives the evidence available at either observed boundary.
- `activity` counts coverage and observed transitions per bucket. `stability` classifies a newly opened window with a configurable settling time. `bus` reads data lanes after simultaneous transitions at the strobe tick. `latency` matches each known response rise to the earliest pending request and distinguishes timeout, masking, and query end.
- `coincidence` reports intervals in which a threshold of selected lanes is high, could be high due to masking, or cannot be reached. `gate` writes a derived lane using a Boolean combination and minimum observed high duration.
- `clip` writes selected traces at their original timestamps. `append` combines adjacent captures with matching schemas. `join` combines same-clock, same-span captures with separate lane names. `shift` and `retime` write at a new origin or a new rate, respectively. Retime requires every boundary to be representable at the requested rate and takes clock zero as the shared origin.
- `verify` checks the directory, all frame and lane checksums, and every bitstream through its final run. `scan` checks for a sealed archive or reports the continuous validated prefix and the point at which it stopped. `prefix` queries the verified absolute ranges directly from an interrupted original, optionally running a window over the verified frames and printing every missing segment; `handoff` publishes a reopenable sealed archive built only from the contiguous complete prefix. On an unsealed file, `window` and `state` use the same prefix path and annotate `missing span=…` intersections. `gaps` lists masked intervals, and `loss` reports their coverage and simultaneity.
- `compare` matches lanes by name and compares each tick logically. `hunks` returns the contiguous mismatching ranges. `fingerprint` returns a layout-independent per-lane diagnostic CRC and logical run count. Use an exact comparison when checking logical equality.

All ranges are half-open `START END` in absolute ticks. Result tables follow archive order unless an explicit lane order is provided. `fingerprint` sorts by lane name. For `bus`, the first data lane is the least significant bit. A zero in the known mask denotes an unobserved data lane.

A query's `work` row counts the frames, frame bytes, selected lane bytes, bits and runs decoded, and logical ticks represented by those decoded runs. `ticks` is logical coverage, independent of how many loop iterations occurred. The default single-window read verifies each touched frame and fully decodes the selected lanes in it. Opening the directory does not verify the content of all frames.

## Interrupted recordings and handoff

When acquisition stops unexpectedly, the header still declares the originally planned end while only some blocks are complete and verified. Recovery never modifies that original scene file: every recovery command opens it read-only.

```sh
# Record a capture that pauses after two of three frames (no directory).
"$wf" record demo/rack.wfv 100 124 demo/stopped.wfv --block 8 --prefix 2
# List the verified absolute ranges straight from the original, plus the
# planned segments that are still missing. Exit code 7 for an unsealed prefix.
"$wf" prefix demo/stopped.wfv
# Query a window from the raw prefix; the verified clip is returned and every
# missing intersection is printed as `missing span=START..END`.
"$wf" prefix demo/stopped.wfv 103 118 --lanes source,trigger
# The ordinary window/state commands also fall back to the verified prefix on
# a file that has no directory and annotate the missing segments.
"$wf" window demo/stopped.wfv 103 118 --lanes source,trigger
# Publish the handoff edition: a standard sealed archive containing only the
# frames that are complete and contiguous from block zero.
"$wf" handoff demo/stopped.wfv demo/handoff.wfv
"$wf" verify demo/handoff.wfv
```

`handoff` copies the verified frames byte-for-byte and writes a fresh header spanning exactly the confirmed prefix `[capture start, confirmed end)` with the same identity, ordered lane schema, clock rate, block grid and absolute tick values, followed by a new directory and trailer. The result is reopened and fully verified before the command reports success, so every normal command (`inspect`, `window`, `compare`, …) works on it. The original header's planned range is reported as `intended=…` alongside the delivered `verified=…` range. If block zero is not complete and verified (absent, truncated or invalid), `handoff` refuses with a format/integrity error (exit 4) and creates no output file. Writing the destination onto the source path (even with `--replace`, or through a symlink/hard link to the same inode) is rejected as a conflict (exit 6). `--replace` otherwise replaces an existing *destination* as usual; `prefix` and `handoff` are also reachable through the `ranges`/`recover` and `seal`/`finalize`/`deliver` aliases.

The same workflow is available as a library through `wavefoundry::handoff` (with a `wavefoundry::recovery` alias): `inventory_of`, `scan_inventory`, `fetch_prefix`/`fetch_prefix_inventory`, and `handoff_archive`.

## Captures and durability

The run input grammar uses a header `WFT1 IDENTITY HZ START END`, a line `lane NAME` per lane, and `run LENGTH STATE` lines belonging to that lane. Each lane covers the capture. States are `0`, `1`, and `x`. The event grammar uses `WFEVT1` and the same header fields, then `lane NAME STATE` for initial values and sorted `at TICK LANE STATE` events. Multiple lanes can change at the same tick. Blank lines and comments beginning with `#` are accepted.

`pack` and the derivation commands use a sibling temporary file for publication. Existing destinations require `--replace` on commands that accept it. `record` is an acquisition replay that writes frames directly to a new path. It accepts `--prefix N` to pause after N flushed frames, and `--flush-every N` to control periodic durability. `scan` can check that recording while it is unsealed. Normal random access to a sealed archive uses the directory; the recovery commands (`prefix`, and `window`/`state` on a directory-less file) instead scan the contiguous verified prefix directly.

Exit codes 2–6 distinguish invalid input, I/O failure, format or integrity error, limits, and conflicts. A valid unsealed prefix report exits 7. A completed comparison with differences exits 8.

[Container layout](docs/WFV1.md)
