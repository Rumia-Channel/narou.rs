#!/usr/bin/env python3
"""Canonicalize cargo-about license notice ordering and grouping.

cargo-about 0.9.3 may emit blocks for licenses with the same name in a
nondeterministic order, and may split or merge crates that carry identical
license text. Merge blocks with identical heading and text, sort their Used by
lists, and sort the blocks so committed notices match regenerated output on
every run and platform.
"""
from __future__ import annotations

from pathlib import Path
import sys

SECTION_5 = "## 5. Cargo dependency license texts\n"
SECTION_6 = "## 6. Note\n"


def parse_block(block: str) -> tuple[str, set[str], str]:
    before, rest = block.split("\n```text\n", 1)
    text, after = rest.rsplit("\n```", 1)
    if after.strip():
        raise SystemExit(f"unexpected text after license fence: {after!r}")
    lines = before.splitlines()
    heading = lines[0]
    if not heading.startswith("### "):
        raise SystemExit(f"unexpected license heading: {heading!r}")
    try:
        used_index = lines.index("Used by:")
    except ValueError as error:
        raise SystemExit(f"missing Used by list for {heading}") from error
    used = set()
    for line in lines[used_index + 1:]:
        if line.startswith("- "):
            used.add(line)
        elif line.strip():
            raise SystemExit(f"unexpected Used by line: {line!r}")
    if not used:
        raise SystemExit(f"empty Used by list for {heading}")
    return heading, used, text


def render_block(heading: str, used: set[str], text: str) -> str:
    return heading + "\n\nUsed by:\n" + "\n".join(sorted(used)) + "\n\n```text\n" + text + "\n```"


def normalize_notice(text: str) -> str:
    heading_marker = "\n" + SECTION_5
    section_start = text.find(heading_marker)
    if section_start < 0:
        raise SystemExit("missing section 5 heading")
    body_start = section_start + len(heading_marker)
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
    raw_blocks: list[str] = []
    current: list[str] = []
    in_fence = False
    for line in body[first:].splitlines():
        if line.startswith("```"):
            in_fence = not in_fence
        if not in_fence and line.startswith("### ") and current:
            raw_blocks.append("\n".join(current))
            current = [line]
        else:
            current.append(line)
    if current:
        raw_blocks.append("\n".join(current))
    merged: dict[tuple[str, str], set[str]] = {}
    for raw in raw_blocks:
        heading, used, license_text = parse_block(raw.rstrip("\n"))
        merged.setdefault((heading, license_text), set()).update(used)
    blocks = [
        render_block(heading, used, license_text)
        for (heading, license_text), used in sorted(merged.items())
    ]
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
