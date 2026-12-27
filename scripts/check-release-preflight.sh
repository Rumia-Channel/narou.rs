#!/usr/bin/env bash
# Lightweight release preflight to run after updating versions and before merging main.
# Heavy compilation checks (cargo check/clippy/test) remain separate release steps.
set -euo pipefail

usage() {
    echo "Usage: $0 [--base <git-ref>]"
    echo "  --base defaults to origin/main: the main commit the release will merge into."
}

base_ref="origin/main"
seen_base=false
while (($# > 0)); do
    case "$1" in
        --base)
            if (($# < 2)) || [[ -z "$2" ]]; then
                echo "check-release-preflight: --base requires a git ref" >&2
                usage >&2
                exit 2
            fi
            if [[ "$seen_base" == true ]]; then
                echo "check-release-preflight: --base may only be specified once" >&2
                exit 2
            fi
            base_ref="$2"
            seen_base=true
            shift 2
            ;;
        --base=*)
            if [[ "$seen_base" == true ]]; then
                echo "check-release-preflight: --base may only be specified once" >&2
                exit 2
            fi
            base_ref="${1#--base=}"
            if [[ -z "$base_ref" ]]; then
                echo "check-release-preflight: --base requires a git ref" >&2
                usage >&2
                exit 2
            fi
            seen_base=true
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "check-release-preflight: unknown argument: $1" >&2
            usage >&2
            exit 2
            ;;
    esac
done

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "${root}"
# Keep Python output deterministic when Git Bash on Windows invokes native Python.
export PYTHONUTF8=1
python_bin="${PYTHON:-python}"
"${python_bin}" scripts/sync-license-versions.py --check
"${python_bin}" scripts/check-license-table.py
bash scripts/check-rustfmt-gate.sh --base "${base_ref}"
