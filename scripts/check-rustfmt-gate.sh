#!/usr/bin/env bash
# Shared changed-file rustfmt gate for Container CI and local release preflight.
#
# CI mode (no arguments) derives its base exactly as Container CI does:
#   pull_request -> merge-base(PR_BASE, HEAD)
#   push         -> PUSH_BEFORE, or HEAD^ when the push has no usable before SHA
#   otherwise    -> HEAD^
#
# Local pre-release mode:
#   scripts/check-rustfmt-gate.sh --base <git-ref>
# compares <git-ref> with the current working tree, including staged, unstaged
# and untracked Rust files. Use the main commit that the release will merge into.
set -euo pipefail

usage() {
    echo "Usage: $0 [--base <git-ref>]"
    echo "  No arguments: Container CI event-based base selection."
    echo "  --base REF: check the current working tree against REF before release."
}

mode="ci"
base_ref=""
while (($# > 0)); do
    case "$1" in
        --base)
            if (($# < 2)) || [[ -z "$2" ]]; then
                echo "check-rustfmt-gate: --base requires a git ref" >&2
                usage >&2
                exit 2
            fi
            if [[ "$mode" == "local" ]]; then
                echo "check-rustfmt-gate: --base may only be specified once" >&2
                exit 2
            fi
            mode="local"
            base_ref="$2"
            shift 2
            ;;
        --base=*)
            if [[ "$mode" == "local" ]]; then
                echo "check-rustfmt-gate: --base may only be specified once" >&2
                exit 2
            fi
            base_ref="${1#--base=}"
            if [[ -z "$base_ref" ]]; then
                echo "check-rustfmt-gate: --base requires a git ref" >&2
                usage >&2
                exit 2
            fi
            mode="local"
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "check-rustfmt-gate: unknown argument: $1" >&2
            usage >&2
            exit 2
            ;;
    esac
done

if [[ "$mode" == "local" ]]; then
    if ! git rev-parse --verify -q "${base_ref}^{commit}" >/dev/null; then
        echo "check-rustfmt-gate: base ref ${base_ref} is not a commit" >&2
        exit 2
    fi
    base_commit="$(git rev-parse "${base_ref}^{commit}")"
else
    event_name="${EVENT_NAME:-}"
    pr_base="${PR_BASE:-}"
    push_before="${PUSH_BEFORE:-}"
    if [ "${event_name}" = "pull_request" ]; then
        if ! git cat-file -e "${pr_base}^{commit}" 2>/dev/null; then
            git fetch --no-tags --depth=1 origin "${pr_base}" || true
        fi
        if ! git cat-file -e "${pr_base}^{commit}" 2>/dev/null; then
            echo "::warning::PR base commit ${pr_base} is not available locally; skipping the changed-file rustfmt gate"
            exit 0
        fi
        base_commit="$(git merge-base "${pr_base}" HEAD)"
    elif [ "${event_name}" = "push" ] && [ -n "${push_before}" ] && [ "${push_before}" != "0000000000000000000000000000000000000000" ] && git cat-file -e "${push_before}^{commit}" 2>/dev/null; then
        base_commit="${push_before}"
    elif git rev-parse --verify -q HEAD^ >/dev/null; then
        base_commit="$(git rev-parse HEAD^)"
    else
        echo "::notice::No base commit available; skipping the changed-file rustfmt gate"
        exit 0
    fi
fi

if [[ "$mode" == "local" ]]; then
    mapfile -t files < <(
        {
            git diff --name-only --diff-filter=ACMR "${base_commit}" -- '*.rs'
            git ls-files --others --exclude-standard -- '*.rs'
        } | grep -v '^vendor/' | LC_ALL=C sort -u || true
    )
else
    mapfile -t files < <(git diff --name-only --diff-filter=ACMR "${base_commit}..HEAD" -- '*.rs' | grep -v '^vendor/' || true)
fi
if [ "${#files[@]}" -eq 0 ]; then
    echo "No added or modified Rust files since ${base_commit}"
    exit 0
fi
# The existing tree is not rustfmt-clean. Gate strictly on newly added
# files and on modified files that were already clean at the base commit;
# pre-existing drifted files are reported as a warning instead of forcing
# an unrelated whole-file reformat.
strict=()
legacy=()
for file in "${files[@]}"; do
    if ! git cat-file -e "${base_commit}:${file}" 2>/dev/null; then
        strict+=("${file}")
        continue
    fi
    tmpdir="$(mktemp -d)"
    git show "${base_commit}:${file}" | tr -d '\r' > "${tmpdir}/base.rs"
    if rustfmt --edition 2024 --check --quiet "${tmpdir}/base.rs" >/dev/null 2>&1; then
        strict+=("${file}")
    else
        legacy+=("${file}")
    fi
    rm -rf "${tmpdir}"
done
if [ "${#legacy[@]}" -gt 0 ]; then
    echo "::warning::rustfmt gate skipped for modified files that were already unformatted at ${base_commit}: ${legacy[*]}"
fi
if [ "${#strict[@]}" -eq 0 ]; then
    echo "No newly added or previously-clean Rust files require formatting."
    exit 0
fi
printf 'rustfmt checking: %s\n' "${strict[@]}"
rustfmt --edition 2024 --check "${strict[@]}"
