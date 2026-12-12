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
"$wf" pulses "$directory/rack.wfv" 106 110 --lanes trigger
"$wf" pulses "$directory/rack.wfv" 106 110 --lanes trigger --outside 6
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
