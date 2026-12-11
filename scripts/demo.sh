#!/bin/sh
set -eu

wf=${WAVEFOUNDRY:-target/release/wavefoundry}
case "$wf" in
    /*) ;;
    *) wf="$PWD/$wf" ;;
esac
directory=$(mktemp -d "${TMPDIR:-/tmp}/wavefoundry-demo.XXXXXX")
printf 'Demo output: %s\n' "$directory"

"$wf" pack fixtures/valve-rack.wft "$directory/rack.wfv" --block 8
"$wf" ingest fixtures/valve-rack.events "$directory/events.wfv" --block 5
"$wf" verify "$directory/rack.wfv"
"$wf" profile "$directory/events.wfv"
"$wf" compare "$directory/rack.wfv" "$directory/events.wfv" 100 124
"$wf" window "$directory/rack.wfv" 103 118 --lanes trigger,source
"$wf" clip "$directory/rack.wfv" 104 120 "$directory/clip.wfv" --block 3 --lanes source
"$wf" inspect "$directory/clip.wfv"
"$wf" record "$directory/rack.wfv" 100 124 "$directory/stopped.wfv" --block 8 --prefix 2
if "$wf" scan "$directory/stopped.wfv"; then
    echo "expected an unsealed recording" >&2
    exit 1
else
    status=$?
    test "$status" -eq 7
fi

# Duty recovery, step 1: query the already-verified absolute ranges directly
# from the interrupted original. The inventory names every complete frame and
# the planned segment that is still missing.
if "$wf" prefix "$directory/stopped.wfv"; then
    echo "expected prefix inventory to report an unsealed prefix" >&2
    exit 1
else
    status=$?
    test "$status" -eq 7
fi

# A window crossing the stop reports the verified clip and the exact missing
# intersection; like scan, a valid unsealed prefix report exits 7.
if "$wf" prefix "$directory/stopped.wfv" 103 118 --lanes source,trigger; then
    echo "expected the prefix window to report an unsealed prefix" >&2
    exit 1
else
    status=$?
    test "$status" -eq 7
fi
"$wf" window "$directory/stopped.wfv" 103 118 --lanes source,trigger || test $? -eq 7

# Duty recovery, step 2: hand off a sealed edition containing only the frames
# that are complete and contiguous from block zero. Lanes, clock and absolute
# ticks are preserved; the new header ends at the confirmed prefix boundary so
# every ordinary command can reopen the file.
"$wf" handoff "$directory/stopped.wfv" "$directory/handoff.wfv"
"$wf" verify "$directory/handoff.wfv"
"$wf" inspect "$directory/handoff.wfv"
"$wf" window "$directory/handoff.wfv" 103 116 --lanes source,trigger

# A recording whose first frame never completed is not deliverable: handoff
# fails and creates no destination.
header_len=$(od -An -tu4 -j4 -N4 "$directory/stopped.wfv" | tr -d ' ')
head -c "$header_len" "$directory/stopped.wfv" > "$directory/first-frame-missing.wfv"
if "$wf" handoff "$directory/first-frame-missing.wfv" "$directory/refused.wfv"; then
    echo "expected handoff to refuse a missing first frame" >&2
    exit 1
else
    test "$?" -ne 0
fi
test ! -e "$directory/refused.wfv"

# Every recovery operation only reads the scene original; verify its checksum
# before and after further queries and a replace-mode delivery to another path.
before=$(sha256sum "$directory/stopped.wfv" | cut -d' ' -f1)
"$wf" prefix "$directory/stopped.wfv" >/dev/null || test $? -eq 7
"$wf" handoff "$directory/stopped.wfv" "$directory/handoff-again.wfv" --replace
after=$(sha256sum "$directory/stopped.wfv" | cut -d' ' -f1)
test "$before" = "$after"
printf 'Handoff edition: %s\n' "$directory/handoff.wfv"
