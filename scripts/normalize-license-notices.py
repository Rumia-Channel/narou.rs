#!/usr/bin/env python3
"""Canonicalize cargo-about license notice ordering.

cargo-about 0.9.3 may emit blocks for licenses with the same name in a
nondeterministic order. Sort those blocks and their Used by lists so the
committed notices match regenerated output on every run and platform.
"""
from __future__ import annotations

from pathlib import Path
import sys

SECTION_5 = "## 5. Cargo dependency license texts\n"
SECTION_6 = "## 6. Note\n"


def normalize_block(block: str) -> str:
    lines = block.splitlines()
    for index, line in enumerate(lines):
        if line != "Used by:":
            continue
        end = index + 1
        while end < len(lines) and lines[end].startswith("- "):
            end += 1
        lines[index + 1:end] = sorted(lines[index + 1:end])
        break
    return "\n".join(lines)


def normalize_notice(text: str) -> str:
    heading = "\n" + SECTION_5
    section_start = text.find(heading)
    if section_start < 0:
        raise SystemExit("missing section 5 heading")
    body_start = section_start + len(heading)
    footer_start = text.find("\n" + SECTION_6, body_start)
    if footer_start < 0:
        raise SystemExit("missing section 6 footer")
    head = text[:body_start]
    body = text[body_start:footer_start]
    footer = text[footer_start + 1:]
    first = body.find("### ")
    if first < 0:
        raise SystemExit("missing license blocks")
    intro = body[:first]
    blocks: list[str] = []
    current: list[str] = []
    in_fence = False
    for line in body[first:].splitlines():
        if line.startswith("```"):
            in_fence = not in_fence
        if not in_fence and line.startswith("### ") and current:
            blocks.append("\n".join(current))
            current = [line]
        else:
            current.append(line)
    if current:
        blocks.append("\n".join(current))
    blocks = sorted(normalize_block(block.rstrip("\n")) for block in blocks)
    return head + intro + "\n\n".join(blocks) + "\n\n\n" + footer


def main(paths: list[str]) -> int:
    if not paths:
        print("usage: normalize-license-notices.py <notice.md> [...]", file=sys.stderr)
        return 2
    for name in paths:
        path = Path(name)
        original = path.read_text(encoding="utf-8")
        normalized = normalize_notice(original)
        if normalized != original:
            path.write_text(normalized, encoding="utf-8", newline="\n")
            print(f"normalized {path}")
        else:
            print(f"already normalized {path}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
