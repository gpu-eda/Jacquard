#!/usr/bin/env bash
# Pre-push checks. The CI lint job calls this script one check at a time, so
# local and CI runs share one definition of each check. See "Before you push"
# in docs/development.md.
set -uo pipefail

all_checks=(versions runner-images ruff actionlint rustfmt doc-links clippy gpu-build)
slow_checks=(clippy gpu-build)

usage() {
    cat <<EOF
usage: scripts/check.sh [--quick] [CHECK...]

Runs the named checks, or all of them, and reports every failure before
exiting non-zero.

  --quick   skip the slow checks (${slow_checks[*]})

checks: ${all_checks[*]}
EOF
}

# Exit status a check returns when it can't run here, e.g. no GPU SDK.
readonly SKIPPED=3

check_versions() {
    python3 scripts/bump_version.py --check
}

check_runner-images() {
    # No workflow may use the moving `ubuntu-latest` label: see "Runner image"
    # at the top of .github/workflows/ci.yml. Comment lines are exempt.
    if grep -nE '^[^#]*ubuntu-lates[t]' .github/workflows/*.yml; then
        echo "Name a fixed runner image. See 'Runner image' at the top of ci.yml."
        return 1
    fi
}

check_ruff() {
    # Ruff finds the files itself, honouring .gitignore and each workspace
    # member's [tool.ruff] table.
    uv run --only-group lint ruff check
}

check_actionlint() {
    # Runs through uv so the pinned shellcheck is on PATH: without it,
    # actionlint silently skips the `run:` blocks.
    uv run --only-group lint actionlint
}

check_rustfmt() {
    # Not `cargo fmt --all`, which reaches into the vendor/eda-infra-rs
    # submodule. A new top-level Rust source directory needs adding here.
    git ls-files 'src/*.rs' 'src/**/*.rs' 'crates/**/*.rs' 'benches/*.rs' \
        | xargs rustfmt --edition 2021 --check
}

check_doc-links() {
    python3 docs/scripts/check_doc_links.py
}

check_clippy() {
    # Fails on errors, not warnings: clippy's exit status already means that.
    cargo clippy --lib
}

check_gpu-build() {
    # `cargo test --lib` and `cargo clippy --lib` never compile
    # src/bin/jacquard.rs, which needs a GPU feature. Type-check it with
    # whichever backend this machine has.
    local feature
    if [[ "$(uname -s)" == Darwin ]]; then
        feature=metal
    elif command -v nvcc >/dev/null; then
        feature=cuda
    elif command -v hipcc >/dev/null; then
        feature=hip
    else
        echo "no GPU SDK found (Metal, nvcc or hipcc)"
        return "$SKIPPED"
    fi
    cargo check --features "$feature" --bin jacquard
}

quick=0
selected=()
for arg in "$@"; do
    case "$arg" in
        --quick) quick=1 ;;
        -h|--help) usage; exit 0 ;;
        -*) usage >&2; exit 2 ;;
        *)
            if ! declare -F "check_$arg" >/dev/null; then
                echo "unknown check: $arg" >&2
                usage >&2
                exit 2
            fi
            selected+=("$arg")
            ;;
    esac
done
if (( ${#selected[@]} == 0 )); then
    for c in "${all_checks[@]}"; do
        if (( quick )) && [[ " ${slow_checks[*]} " == *" $c "* ]]; then
            continue
        fi
        selected+=("$c")
    done
fi

cd "$(git rev-parse --show-toplevel)" || exit 2
log_dir=$(mktemp -d "${TMPDIR:-/tmp}/jacquard-check.XXXXXX")

failed=()
for c in "${selected[@]}"; do
    log="$log_dir/$c.log"
    printf '==> %s\n' "$c"
    "check_$c" >"$log" 2>&1
    status=$?
    case $status in
        0) echo "    ok" ;;
        "$SKIPPED") echo "    skipped: $(tail -n 1 "$log")" ;;
        *)
            echo "    FAILED"
            sed 's/^/    /' "$log"
            failed+=("$c")
            ;;
    esac
done

if (( ${#failed[@]} )); then
    printf '\nFailed: %s\n' "${failed[*]}"
    exit 1
fi
if (( ${#selected[@]} > 1 )); then
    printf '\nAll checks passed.\n'
fi
