#!/usr/bin/env bash
# SPDX-License-Identifier: BUSL-1.1
# Tests that the tests catch each small change that cargo-mutants makes to the library: those to the lines
# changed since origin/$BASE, or all of them where BASE is empty.
#
# Usage: ci/mutants.sh plan           prints how many shards to cut them into, for a workflow's outputs
#        ci/mutants.sh run <n>/<of>   tests one shard, counted from 0
set -euo pipefail
cd "$(dirname "$0")/.."

# About how many a shard has, and the most shards.
each=40
most=20

changes=()
if [[ -n ${BASE-} ]]; then
    diff=$(mktemp)
    trap 'rm -f "$diff"' EXIT
    git diff "origin/$BASE...HEAD" >"$diff"
    changes=(--in-diff "$diff")
fi

case ${1-} in
plan)
    count=0
    # cargo-mutants takes a diff with nothing in it for a mistake.
    if [[ -z ${BASE-} || -s $diff ]]; then
        count=$(cargo mutants --list "${changes[@]}" | wc -l)
    fi
    of=$(((count + each - 1) / each))
    of=$((of < most ? of : most))
    echo "$count mutants, in $of shards" >&2
    echo "of=$of"
    echo "shards=[$(seq -s, 1 "$of")]"
    ;;
run)
    # What each mutant is built from is built once, and each then builds what it changes. That is in the checkout:
    # in a copy, as cargo-mutants makes them otherwise, the first mutant would build every dependency again. A
    # runner's checkout is thrown away, and one of a person's isn't, so elsewhere than in CI it is in a copy.
    export CARGO_INCREMENTAL=1
    place=()
    if [[ -n ${CI-} ]]; then
        # The tests write some gigabytes to disks that are files, over and over, and a runner's disk is slow.
        export TMPDIR=/dev/shm
        cargo nextest run --workspace --no-run --cargo-profile mutants
        place=(--in-place)
    fi
    # The Rust job runs the tests on the code as it is.
    # Those of one place in the code take about as long as each other, so they are dealt out.
    cargo mutants --shard "$2" --sharding round-robin --baseline=skip "${place[@]}" "${changes[@]}"
    # A test that is stopped leaves its disks in memory. Had that filled, every mutant after it would have failed for want of room.
    if [[ -n ${CI-} ]]; then
        free=$(df --output=avail --block-size=1M "$TMPDIR" | tail -1)
        echo "$free MiB of memory left for disks"
        ((free > 1024))
    fi
    ;;
*)
    echo "usage: ci/mutants.sh plan | run <n>/<of>" >&2
    exit 2
    ;;
esac
