# WaveFoundry

WaveFoundry stores multichannel digital pulse captures in a lossless block container. The library supports incremental acquisition, random access to time windows, derived captures, and integrity checks. Each capture has its own absolute tick range, clock rate, identity, and ordered lane schema. A lane records low, high, or masked intervals. Masked samples indicate lost observation.

WaveFoundry uses the Rust standard library. A normal checkout can build, record, decode, and verify local captures as an ordinary user.

```sh
cargo build --release --locked --offline
sh scripts/demo.sh
cargo test --locked --offline
```

The demo records the sparse events in `fixtures/valve-rack.events` and independently packs the equivalent run capture. It compares the two physical layouts, queries a window, recuts a capture, and scans a recording paused before its directory was written. The temporary output directory is printed so you can reopen the results. Set `WAVEFOUNDRY` to use a different build.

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
- `window` reports both selected lanes and clipped logical runs. `state` queries a single tick. `edges` reports changes between samples inside the requested window. `weave` returns intervals with a constant combined state. `pulses` finds trigger pulses by their rising edge and reconstructs the full pulse from the real rise/fall positions, optionally verifying a bounded number of ticks outside the window. `episodes` gives the evidence available at either observed boundary.
- `activity` counts coverage and observed transitions per bucket. `stability` classifies a newly opened window with a configurable settling time. `bus` reads data lanes after simultaneous transitions at the strobe tick. `latency` matches each known response rise to the earliest pending request and distinguishes timeout, masking, and query end.
- `coincidence` reports intervals in which a threshold of selected lanes is high, could be high due to masking, or cannot be reached. `gate` writes a derived lane using a Boolean combination and minimum observed high duration.
- `clip` writes selected traces at their original timestamps. `append` combines adjacent captures with matching schemas. `join` combines same-clock, same-span captures with separate lane names. `shift` and `retime` write at a new origin or a new rate, respectively. Retime requires every boundary to be representable at the requested rate and takes clock zero as the shared origin.
- `verify` checks the directory, all frame and lane checksums, and every bitstream through its final run. `scan` checks for a sealed archive or reports the continuous validated prefix and the point at which it stopped. `gaps` lists masked intervals, and `loss` reports their coverage and simultaneity.
- `compare` matches lanes by name and compares each tick logically. `hunks` returns the contiguous mismatching ranges. `fingerprint` returns a layout-independent per-lane diagnostic CRC and logical run count. Use an exact comparison when checking logical equality.

All ranges are half-open `START END` in absolute ticks. Result tables follow archive order unless an explicit lane order is provided. `fingerprint` sorts by lane name. For `bus`, the first data lane is the least significant bit. A zero in the known mask denotes an unobserved data lane.

A query's `work` row counts the frames, frame bytes, selected lane bytes, bits and runs decoded, and logical ticks represented by those decoded runs. `ticks` is logical coverage, independent of how many loop iterations occurred. The default single-window read verifies each touched frame and fully decodes the selected lanes in it. Opening the directory does not verify the content of all frames.

### Narrow-window pulse reconstruction

A narrow trigger window often catches only one high fragment of a pulse. `pulses` therefore attributes a pulse to `START END` only when its **rising edge** (the start of the maximal High run) lies inside the half-open window; a high tail whose rise is before `START` is not reported. The command then reads beyond the window to locate the actual falling edge, so `span` and `length` describe the complete pulse (`rise..fall`), not the clipped fragment.

Each reported line keeps the historical prefix and adds the reconstruction evidence:

```sh
"$wf" pulses demo/rack.wfv 106 110 --lanes trigger
# pulse lane=trigger span=108..116 length=8 rise=108 fall=116 status=closed closure=closed closed=true reason=- quality=complete
# pulse_summary window=106..110 verified=106..124 outside=- pulses=1 closed=1 unconfirmed=0 limited=0
```

If High is followed by masking before a Low run is seen, or the capture ends while the pulse is still high, the pulse is printed with `status=unconfirmed closure=open` and `reason=masked` or `reason=capture-end` (the matching `quality` is `masked-boundary` or `capture-boundary`); `fall=-` because closure is not confirmed.

`--outside N` (aliases `--lookahead`, `--extend`, `--outside-limit`, `--limit`, and similar) limits verification to at most `N` ticks past `END`; without it the command verifies through the capture end. When the budget stops before closure, the pulse gets `reason=outside-limit`, and an explicit `pulse_limit window=.. outside=N verified_end=.. capture_end=.. limited=K` line states that the cap was reached. The trailing `pulse_summary` always reports counts and the `limited` total. `--minimum N` filters on the observed high duration and must be positive. The library entry points are `wavefoundry::window::pulses` with `PulseQuery { minimum, outside }`, `reconstruct_pulses` for an in-memory capture, and the `PulseReport`/`Pulse`/`PulseStatus` types.

## Captures and durability

The run input grammar uses a header `WFT1 IDENTITY HZ START END`, a line `lane NAME` per lane, and `run LENGTH STATE` lines belonging to that lane. Each lane covers the capture. States are `0`, `1`, and `x`. The event grammar uses `WFEVT1` and the same header fields, then `lane NAME STATE` for initial values and sorted `at TICK LANE STATE` events. Multiple lanes can change at the same tick. Blank lines and comments beginning with `#` are accepted.

`pack` and the derivation commands use a sibling temporary file for publication. Existing destinations require `--replace` on commands that accept it. `record` is an acquisition replay that writes frames directly to a new path. It accepts `--prefix N` to pause after N flushed frames, and `--flush-every N` to control periodic durability. `scan` can check that recording while it is unsealed. Normal random access requires a sealed archive.

Exit codes 2–6 distinguish invalid input, I/O failure, format or integrity error, limits, and conflicts. A valid unsealed prefix report exits 7. A completed comparison with differences exits 8.

[Container layout](docs/WFV1.md)
