#!/usr/bin/env bash
# SAME-OUTPUT-TEST.sh — thin launcher for the whole same-output check. All test logic lives in
# Rust: tests/same_output.rs, whose ignored tests this runs (a plain `cargo test` runs its quick
# ones). Every way of folding, on 1, 2, 3, 5, 8 and all the CPUs this may use, must write the same
# bytes, say the same and end the same, and unfold back: on inputs of its own, 8 MiB of each kind
# and examples/data's files together, or on the files and folders given.
#
#   ./SAME-OUTPUT-TEST.sh                    its own inputs
#   ./SAME-OUTPUT-TEST.sh FILE FOLDER ...    these instead: a file alone, a folder's files together
#   SAME_OUTPUT_AGAINST=HEAD ./SAME-OUTPUT-TEST.sh
#                                            and the same bytes as another orimoji writes: a binary,
#                                            or a git revision, built once and kept for next time
#
# The tests also read SAME_OUTPUT_THREADS (1,2,3,5,8,all), SAME_OUTPUT_SIZE (8M), SAME_OUTPUT_REPEAT
# (1) and SAME_OUTPUT_WAYS (every way); see tests/same_output.rs.
#
# It builds them for release, then runs them in a memory cage of their own: a systemd user service
# held to SAME_OUTPUT_MEMORY_MAX (6G) with no swap, so that a fold that runs away is killed alone,
# not the machine with it. (A service, not a scope: a terminal such as Konsole moves what runs in
# its tabs out of a scope.) The cage holds the check, not the rest of the machine: close what holds
# much memory first. What the check says is kept in <target>/tmp/same-output/report-<time>.txt.
set -euo pipefail

# The inputs, as paths from anywhere, passed on as PATH is: `:` between them.
if (($#)); then
  inputs=()
  for path in "$@"; do
    path=$(realpath -e -- "$path")
    if [[ $path == *:* ]]; then
      echo "SAME-OUTPUT-TEST.sh: $path has a \`:\` in it, which can't be passed on" >&2
      exit 2
    fi
    inputs+=("$path")
  done
  SAME_OUTPUT_INPUTS=$(IFS=:; printf '%s' "${inputs[*]}")
  export SAME_OUTPUT_INPUTS
fi
# The other orimoji, when it is a binary: as a path from anywhere too.
if [[ -n ${SAME_OUTPUT_AGAINST:-} && -f $SAME_OUTPUT_AGAINST ]]; then
  SAME_OUTPUT_AGAINST=$(realpath -e -- "$SAME_OUTPUT_AGAINST")
  export SAME_OUTPUT_AGAINST
fi
cd "$(dirname "${BASH_SOURCE[0]}")"

export SAME_OUTPUT_MEMORY_MAX=${SAME_OUTPUT_MEMORY_MAX:-6G}
if [[ ! $SAME_OUTPUT_MEMORY_MAX =~ ^[0-9]+[KMGT]?$ ]]; then
  echo "SAME-OUTPUT-TEST.sh: SAME_OUTPUT_MEMORY_MAX is bytes, or a number and K, M, G or T" >&2
  exit 2
fi
if ! command -v systemd-run > /dev/null; then
  echo "SAME-OUTPUT-TEST.sh: systemd-run isn't here to make the memory cage. Without one:" >&2
  echo "  cargo test --release --test same_output -- --ignored --test-threads=1 --nocapture" >&2
  exit 2
fi
target=$(cargo metadata --format-version 1 --no-deps |
  sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')
work=${target:-target}/tmp/same-output
mkdir -p "$work"

# Another orimoji to write the same: a git revision is built into a folder of its own, once.
if [[ -n ${SAME_OUTPUT_AGAINST:-} && ! -f $SAME_OUTPUT_AGAINST ]]; then
  revision=$SAME_OUTPUT_AGAINST
  if ! commit=$(git rev-parse --verify --quiet "$revision^{commit}"); then
    echo "SAME-OUTPUT-TEST.sh: SAME_OUTPUT_AGAINST, $revision, is neither a file nor a revision" >&2
    exit 2
  fi
  build=$work/builds/$commit
  if [[ ! -x $build/target/release/orimoji ]]; then
    echo "building orimoji from $revision (${commit:0:10}) for release ..."
    mkdir -p "$build/source"
    git archive "$commit" | tar -x -C "$build/source"
    cargo build --release --quiet --manifest-path "$build/source/Cargo.toml" \
      --target-dir "$build/target"
  fi
  SAME_OUTPUT_AGAINST=$(realpath -e -- "$build/target/release/orimoji")
  export SAME_OUTPUT_AGAINST
fi

echo "building the tests for release ..."
tests=$(cargo test --release --test same_output --no-run --message-format=json |
  grep -o '"executable":"[^"]*/same_output-[^"]*"' | sed 's/^"executable":"//; s/"$//' | tail -1)
if [[ -z $tests ]]; then
  echo "SAME-OUTPUT-TEST.sh: cargo named no test binary for tests/same_output.rs" >&2
  exit 1
fi

# The inputs given, or else its own.
if [[ -n ${SAME_OUTPUT_INPUTS:-} ]]; then
  only=(--exact whole_check_of_inputs_given)
else
  only=(--skip whole_check_of_inputs_given)
fi
# What the service is given of this environment, by name: what is given as an argument, any user
# may read. PATH finds taskset.
setenv=(--setenv=PATH)
for name in $(compgen -e); do
  case $name in
    SAME_OUTPUT_* | RUST_BACKTRACE | RUST_LIB_BACKTRACE) setenv+=("--setenv=$name") ;;
  esac
done

unit=orimoji-same-output-$$.service
report=$work/report-$(date +%Y%m%d-%H%M%S).txt
echo "running the whole check in a memory cage of $SAME_OUTPUT_MEMORY_MAX, no swap: $unit"
caged() {
  trap '' INT TERM HUP
  systemd-run --user --unit="$unit" --description="orimoji, the same on any number of threads" \
    --pipe --wait --collect --quiet --same-dir --service-type=exec \
    -p MemoryMax="$SAME_OUTPUT_MEMORY_MAX" -p MemorySwapMax=0 -p OOMPolicy=continue \
    "${setenv[@]}" "$tests" --ignored --test-threads=1 --nocapture "${only[@]}" 2>&1 |
    tee "$report"
}
# Ctrl-C, a kill or the terminal closing must stop the service: systemd-run, ended, leaves it
# running to the check's end. So the check runs in the background, deaf to them, as `wait` ends at
# once on a signal that is trapped (a pipeline in the foreground holds the trap to its own end).
# Then the service is stopped until the check has ended (it may yet be starting), keeping what it
# said, and this ends as that signal ends a command.
signal=
trap 'signal=INT' INT
trap 'signal=TERM' TERM
trap 'signal=HUP' HUP
caged &
caging=$!
status=0
wait "$caging" || status=$?
if [[ -n $signal ]]; then
  while kill -0 "$caging" 2> /dev/null; do
    systemctl --user stop "$unit" 2> /dev/null || true
    sleep 0.2
  done
fi
echo "What it said is kept in $report"
if [[ -n $signal ]]; then
  trap - "$signal"
  kill -s "$signal" "$$"
  exit $((128 + $(kill -l "$signal")))
fi
exit "$status"
