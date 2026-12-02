#!/bin/sh
# Download the DMR id lists and import them into <out>/dmr_ids.sqlite, so
# the web UI shows callsigns for radio ids and names for talkgroups.
#
#   tools/dmr-ids/refresh.sh [out]        (default: out)
#
# Run it now and then (the lists change slowly; weekly is plenty), e.g. from
# cron:  17 4 * * 1  cd ~/sdr-scanner && tools/dmr-ids/refresh.sh ~/out
# Safe while `scanner serve` runs. A failed download keeps the last list.
#
# Environment:
#   SCANNER   the scanner binary (default: scanner on PATH, else
#             target/release/scanner)
#   PNW_URL   PNWDigital's talkgroup CSV; its name carries a date, so
#             point this at the newest one from pnwdigital.net when they
#             post one.
set -eu

out=${1:-out}
RADIOID_URL=${RADIOID_URL:-https://radioid.net/static/user.csv}
PNW_URL=${PNW_URL:-https://pnwdigital.net/wp-content/files/acb/Talkgroups__PNW-all-2026-11-07.csv}
BM_URL=${BM_URL:-https://api.brandmeister.network/v2/talkgroup}

if [ -z "${SCANNER:-}" ]; then
    if command -v scanner >/dev/null 2>&1; then
        SCANNER=scanner
    else
        SCANNER=target/release/scanner
    fi
fi

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

fetch() { # name url file
    if curl -fsSL --retry 3 --max-time 300 -A sdr-scanner -o "$tmp/$3" "$2"; then
        args="${args:-} --$1 $tmp/$3"
    else
        echo "$1: download from $2 failed; keeping the last list" >&2
        failed=1
    fi
}
failed=0
fetch radioid "$RADIOID_URL" user.csv
fetch pnw "$PNW_URL" pnw.csv
fetch brandmeister "$BM_URL" bm.json

if [ -n "${args:-}" ]; then
    # shellcheck disable=SC2086 # the temp paths have no spaces
    "$SCANNER" dmr-ids --out "$out" import $args || failed=1
fi
exit $failed
