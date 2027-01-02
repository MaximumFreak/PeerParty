#!/usr/bin/env bash
# Fast Unix unit and loopback tests without building/embedding hook DLLs.
# Mirrors tests/unit.ps1: detects explicit package/workspace selectors,
# falls back to Linux-testable workspace packages when none are passed,
# caps peerparty_core at --test-threads 6 under nextest, and handles
# nextest exit code 4 (NO_TESTS_RUN) cleanly when splitting core vs others.
#
# Usage:
#   tests/unit.sh
#   tests/unit.sh -p peerparty_hook_colyseus
#   tests/unit.sh --no-nextest -p peerparty_core -- --nocapture

set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

export PEERPARTY_HOOKS=none
export PEERPARTY_LOOPBACK=1
export PEERPARTY_TEST_TURNS=10
export PEERPARTY_NO_BUILD_SHA=1

show_usage() {
    cat <<'EOF'
Usage: tests/unit.sh [OPTIONS] [-- CARGO_TEST_ARGS...]

Run fast Unix unit and loopback tests without building/embedding hook DLLs.

Options:
  -h, --help                Show this help message and exit.
  --no-nextest              Use `cargo test` instead of `cargo nextest`.
  -p, --package PKG         Run tests for the specified package (repeatable).
  --workspace               Run tests for all workspace packages.
  --exclude PKG             Exclude a package (repeatable).
  --manifest-path PATH      Path to Cargo.toml.
  --test-threads N          Override test thread count (default cap of 6 for peerparty_core).
  --                        Stop parsing wrapper options and forward the rest to cargo/test binary.
EOF
}

no_nextest=0
has_target=0
has_workspace=0
has_manifest_path=0
targets_core=0
excludes_core=0
has_test_threads=0
test_threads_args=()
explicit_pkgs=()
excluded_pkgs=()
rest_args=()
cargo_passthrough_args=()
args=("$@")
argc=$#

i=0
while [ "$i" -lt "$argc" ]; do
    a="${args[$i]}"
    case "$a" in
        -h|--help)
            show_usage
            exit 0
            ;;
        --)
            while [ "$i" -lt "$argc" ]; do
                tok="${args[$i]}"
                case "$tok" in
                    --test-threads|--test-threads=*)
                        has_test_threads=1
                        ;;
                esac
                rest_args+=("$tok")
                cargo_passthrough_args+=("$tok")
                i=$((i + 1))
            done
            break
            ;;
        --no-nextest)
            no_nextest=1
            ;;
        -p|--package)
            has_target=1
            cargo_passthrough_args+=("$a")
            if [ $((i + 1)) -lt "$argc" ]; then
                i=$((i + 1))
                pkg="${args[$i]}"
                explicit_pkgs+=("$pkg")
                cargo_passthrough_args+=("$pkg")
                if [ "$pkg" = "peerparty_core" ]; then
                    targets_core=1
                fi
            else
                echo "error: option '$a' requires a package name" >&2
                exit 2
            fi
            ;;
        -p=*|--package=*)
            has_target=1
            cargo_passthrough_args+=("$a")
            pkg="${a#*=}"
            explicit_pkgs+=("$pkg")
            if [ "$pkg" = "peerparty_core" ]; then
                targets_core=1
            fi
            ;;
        --exclude)
            cargo_passthrough_args+=("$a")
            if [ $((i + 1)) -lt "$argc" ]; then
                i=$((i + 1))
                pkg="${args[$i]}"
                excluded_pkgs+=("$pkg")
                cargo_passthrough_args+=("$pkg")
                if [ "$pkg" = "peerparty_core" ]; then
                    excludes_core=1
                fi
            else
                echo "error: option '$a' requires a package name" >&2
                exit 2
            fi
            ;;
        --exclude=*)
            cargo_passthrough_args+=("$a")
            pkg="${a#*=}"
            excluded_pkgs+=("$pkg")
            if [ "$pkg" = "peerparty_core" ]; then
                excludes_core=1
            fi
            ;;
        --test-threads)
            has_test_threads=1
            if [ $((i + 1)) -lt "$argc" ]; then
                i=$((i + 1))
                test_threads_args=(--test-threads "${args[$i]}")
            else
                echo "error: option '--test-threads' requires a thread count" >&2
                exit 2
            fi
            ;;
        --test-threads=*)
            has_test_threads=1
            test_threads_args=("$a")
            ;;
        --workspace)
            has_target=1
            has_workspace=1
            targets_core=1
            cargo_passthrough_args+=("$a")
            ;;
        --manifest-path)
            if [ $((i + 1)) -lt "$argc" ]; then
                has_target=1
                has_manifest_path=1
                rest_args+=("$a")
                cargo_passthrough_args+=("$a")
                i=$((i + 1))
                rest_args+=("${args[$i]}")
                cargo_passthrough_args+=("${args[$i]}")
            else
                echo "error: option '--manifest-path' requires a path" >&2
                exit 2
            fi
            ;;
        --manifest-path=*)
            has_target=1
            has_manifest_path=1
            rest_args+=("$a")
            cargo_passthrough_args+=("$a")
            ;;
        *)
            rest_args+=("$a")
            cargo_passthrough_args+=("$a")
            ;;
    esac
    i=$((i + 1))
done

if [ "$excludes_core" -eq 1 ] && [ "$has_workspace" -eq 1 ] && [ "${#explicit_pkgs[@]}" -eq 0 ]; then
    targets_core=0
fi

is_excluded() {
    local candidate="$1"
    local ex
    for ex in "${excluded_pkgs[@]}"; do
        if [ "$ex" = "$candidate" ]; then
            return 0
        fi
    done
    return 1
}

# When no explicit package/workspace/manifest selector was passed, fall back to
# the Linux-testable workspace packages (applying any --exclude filters cleanly
# so cargo does not reject combining -p with --exclude).
target_pkgs=()
if [ "$has_target" -eq 0 ]; then
    raw_toks="$(python3 tools/workspace_graph.py linux-test-pkgs --cargo-args)" || {
        echo "error: failed to resolve Linux test packages via tools/workspace_graph.py" >&2
        exit 1
    }
    if [ -z "${raw_toks//[[:space:]]/}" ]; then
        echo "error: tools/workspace_graph.py linux-test-pkgs returned no packages" >&2
        exit 1
    fi
    default_toks=()
    while IFS= read -r tok; do
        if [ -n "$tok" ]; then
            default_toks+=("$tok")
        fi
    done < <(printf '%s\n' "$raw_toks" | tr '[:space:]' '\n')
    j=0
    while [ "$j" -lt "${#default_toks[@]}" ]; do
        tok="${default_toks[$j]}"
        if [ "$tok" = "-p" ] && [ $((j + 1)) -lt "${#default_toks[@]}" ]; then
            pkg="${default_toks[$((j + 1))]}"
            j=$((j + 2))
            if [ "${#excluded_pkgs[@]}" -gt 0 ] && is_excluded "$pkg"; then
                continue
            fi
            target_pkgs+=("$pkg")
            if [ "$pkg" = "peerparty_core" ]; then
                targets_core=1
            fi
        else
            j=$((j + 1))
        fi
    done
else
    target_pkgs=("${explicit_pkgs[@]}")
fi

append_cargo_test_threads() {
    local -n _out_ref="$1"
    shift
    local -a _tt_args=()
    while [ "$#" -gt 0 ] && [ "$1" != ":::" ]; do
        _tt_args+=("$1")
        shift
    done
    if [ "$#" -gt 0 ] && [ "$1" = ":::" ]; then
        shift
    fi
    if [ "${#_tt_args[@]}" -gt 0 ]; then
        local _inserted=0
        local _tok
        for _tok in "$@"; do
            _out_ref+=("$_tok")
            if [ "$_inserted" -eq 0 ] && [ "$_tok" = "--" ]; then
                _out_ref+=("${_tt_args[@]}")
                _inserted=1
            fi
        done
        if [ "$_inserted" -eq 0 ]; then
            _out_ref+=(-- "${_tt_args[@]}")
        fi
    else
        _out_ref+=("$@")
    fi
}

if [ "$no_nextest" -eq 1 ] || ! command -v cargo-nextest >/dev/null 2>&1; then
    if [ "$targets_core" -eq 1 ] && [ "$has_test_threads" -eq 0 ] && [ "$has_manifest_path" -eq 0 ] && [ "$has_workspace" -eq 1 ] && [ "${#explicit_pkgs[@]}" -eq 0 ]; then
        core_cargo_args=(test --locked -p peerparty_core)
        append_cargo_test_threads core_cargo_args --test-threads 6 ":::" "${rest_args[@]}"
        cargo "${core_cargo_args[@]}"
        other_cargo_args=(test --locked --workspace --exclude peerparty_core)
        for ex in "${excluded_pkgs[@]}"; do
            other_cargo_args+=(--exclude "$ex")
        done
        other_cargo_args+=("${rest_args[@]}")
        exec cargo "${other_cargo_args[@]}"
    fi
    if [ "$targets_core" -eq 1 ] && [ "$has_test_threads" -eq 0 ] && [ "$has_manifest_path" -eq 0 ] && [ "${#target_pkgs[@]}" -gt 1 ]; then
        core_cargo_args=(test --locked -p peerparty_core)
        append_cargo_test_threads core_cargo_args --test-threads 6 ":::" "${rest_args[@]}"
        other_cargo_args=()
        for pkg in "${target_pkgs[@]}"; do
            if [ "$pkg" != "peerparty_core" ]; then
                other_cargo_args+=(-p "$pkg")
            fi
        done
        if [ "${#other_cargo_args[@]}" -gt 0 ]; then
            cargo "${core_cargo_args[@]}"
            exec cargo test --locked "${other_cargo_args[@]}" "${rest_args[@]}"
        fi
        exec cargo "${core_cargo_args[@]}"
    fi
    cargo_args=(test --locked)
    if [ "$has_target" -eq 0 ]; then
        for pkg in "${target_pkgs[@]}"; do
            cargo_args+=(-p "$pkg")
        done
        base_args=("${rest_args[@]}")
    else
        base_args=("${cargo_passthrough_args[@]}")
    fi
    effective_tt_args=("${test_threads_args[@]}")
    if [ "$targets_core" -eq 1 ] && [ "$has_test_threads" -eq 0 ] && [ "$has_manifest_path" -eq 0 ]; then
        effective_tt_args=(--test-threads 6)
    fi
    append_cargo_test_threads cargo_args "${effective_tt_args[@]}" ":::" "${base_args[@]}"
    exec cargo "${cargo_args[@]}"
fi

core_thread_args=()
if [ "$has_test_threads" -eq 0 ]; then
    core_thread_args=(--test-threads 6)
fi

if [ "$targets_core" -eq 1 ] && [ "$has_manifest_path" -eq 0 ] && [ "$has_workspace" -eq 1 ] && [ "${#explicit_pkgs[@]}" -eq 0 ]; then
    set +e
    cargo nextest run --profile ci "${core_thread_args[@]}" "${test_threads_args[@]}" --locked -p peerparty_core "${rest_args[@]}"
    core_rc=$?
    set -e
    if [ "$core_rc" -ne 0 ] && [ "$core_rc" -ne 4 ]; then
        exit "$core_rc"
    fi
    other_exclude_args=()
    for ex in "${excluded_pkgs[@]}"; do
        other_exclude_args+=(--exclude "$ex")
    done
    set +e
    cargo nextest run --profile ci "${test_threads_args[@]}" --locked --workspace --exclude peerparty_core "${other_exclude_args[@]}" "${rest_args[@]}"
    other_rc=$?
    set -e
    if [ "$other_rc" -ne 0 ] && [ "$other_rc" -ne 4 ]; then
        exit "$other_rc"
    fi
    if [ "$core_rc" -eq 4 ] && [ "$other_rc" -eq 4 ]; then
        exit 4
    fi
    exit 0
fi

if [ "$targets_core" -eq 1 ] && [ "$has_manifest_path" -eq 0 ] && [ "${#target_pkgs[@]}" -gt 1 ]; then
    other_args=()
    for pkg in "${target_pkgs[@]}"; do
        if [ "$pkg" != "peerparty_core" ]; then
            other_args+=(-p "$pkg")
        fi
    done
    set +e
    cargo nextest run --profile ci "${core_thread_args[@]}" "${test_threads_args[@]}" --locked -p peerparty_core "${rest_args[@]}"
    core_rc=$?
    set -e
    if [ "${#other_args[@]}" -gt 0 ]; then
        if [ "$core_rc" -ne 0 ] && [ "$core_rc" -ne 4 ]; then
            exit "$core_rc"
        fi
        set +e
        cargo nextest run --profile ci "${test_threads_args[@]}" --locked "${other_args[@]}" "${rest_args[@]}"
        other_rc=$?
        set -e
        if [ "$other_rc" -ne 0 ] && [ "$other_rc" -ne 4 ]; then
            exit "$other_rc"
        fi
        if [ "$core_rc" -eq 4 ] && [ "$other_rc" -eq 4 ]; then
            exit 4
        fi
        exit 0
    fi
    exit "$core_rc"
fi

nextest_args=(run --profile ci)
if [ "$targets_core" -eq 1 ] && [ "$has_test_threads" -eq 0 ]; then
    nextest_args+=(--test-threads 6)
elif [ "${#test_threads_args[@]}" -gt 0 ]; then
    nextest_args+=("${test_threads_args[@]}")
fi
nextest_args+=(--locked)
if [ "$has_target" -eq 0 ]; then
    for pkg in "${target_pkgs[@]}"; do
        nextest_args+=(-p "$pkg")
    done
    nextest_args+=("${rest_args[@]}")
else
    nextest_args+=("${cargo_passthrough_args[@]}")
fi
exec cargo nextest "${nextest_args[@]}"
