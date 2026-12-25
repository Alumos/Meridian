#!/usr/bin/env python3
"""Keep .agent/CONTINUITY.md small by moving old entries, verbatim, into monthly archives.

An entry is a line starting with "- " at column 0 plus its indented continuation lines; its
date is the first YYYY-MM-DD in that line. Entries containing [KEEP] or [MILESTONE], and
entries without a date, are never moved.

  continuity.py archive [--days N] [--target BYTES] [--dry-run]
  continuity.py archive --only TEXT [--dry-run]   move just the entries containing TEXT
  continuity.py check   [--budget BYTES]          also fails on any entry above LONG_ENTRY
"""

from __future__ import annotations

import argparse
import datetime as dt
import re
import sys
from dataclasses import dataclass, field
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
HOT = ROOT / ".agent" / "CONTINUITY.md"
ARCHIVE_DIR = ROOT / ".agent" / "archive"
DATE = re.compile(r"(20\d\d)-(\d\d)-(\d\d)")
PINNED = ("[KEEP]", "[MILESTONE]")
DEFAULT_DAYS = 2
DEFAULT_BUDGET = 20 * 1024  # check fails above this
DEFAULT_TARGET = 12 * 1024  # archive trims down to this, leaving room to grow
FLOOR_DAYS = 1  # never evict entries from the last day, even over budget
LONG_ENTRY = 800  # bytes; check fails on any longer entry


@dataclass
class Entry:
    lines: list[str]

    @property
    def text(self) -> str:
        return "".join(self.lines)

    @property
    def date(self) -> dt.date | None:
        m = DATE.search(self.lines[0])
        return dt.date(int(m[1]), int(m[2]), int(m[3])) if m else None

    @property
    def pinned(self) -> bool:
        return any(p in self.lines[0] for p in PINNED)


@dataclass
class Section:
    heading: str
    preamble: list[str] = field(default_factory=list)
    entries: list[Entry] = field(default_factory=list)


@dataclass
class Doc:
    header: list[str]
    sections: list[Section]

    def render(self) -> str:
        out = list(self.header)
        for s in self.sections:
            out.append(s.heading)
            out.extend(s.preamble)
            out.extend(e.text for e in s.entries)
            out.append("\n")
        return re.sub(r"\n{3,}", "\n\n", "".join(out)).rstrip("\n") + "\n"

    def section(self, heading: str) -> Section:
        for s in self.sections:
            if s.heading.strip() == heading.strip():
                return s
        s = Section(heading)
        self.sections.append(s)
        return s


def parse(text: str) -> Doc:
    lines = text.splitlines(keepends=True)
    header: list[str] = []
    sections: list[Section] = []
    for line in lines:
        if line.startswith("## "):
            sections.append(Section(line))
        elif not sections:
            header.append(line)
        elif line.startswith("- "):
            sections[-1].entries.append(Entry([line]))
        elif line.strip() and line[0].isspace() and sections[-1].entries:
            sections[-1].entries[-1].lines.append(line)
        elif line.strip():
            target = sections[-1]
            (target.entries[-1].lines if target.entries else target.preamble).append(line)
    return Doc(header, sections)


def size(doc: Doc) -> int:
    return len(doc.render().encode())


def archive(days: int, target: int, dry_run: bool, only: str | None = None) -> int:
    doc = parse(HOT.read_text(encoding="utf-8"))
    today = dt.datetime.now(dt.UTC).date()
    cutoff = today - dt.timedelta(days=days)
    floor = today - dt.timedelta(days=FLOOR_DAYS)
    moved: list[tuple[str, Entry]] = []

    def evict(pred) -> None:
        for s in doc.sections:
            keep = []
            for e in s.entries:
                if not e.pinned and e.date and pred(e):
                    moved.append((s.heading, e))
                else:
                    keep.append(e)
            s.entries = keep

    if only:
        evict(lambda e: only in e.text)
    else:
        evict(lambda e: e.date < cutoff)
    while not only and size(doc) > target:
        candidates = [
            e for s in doc.sections for e in s.entries if not e.pinned and e.date and e.date < floor
        ]
        if not candidates:
            break
        oldest = min(candidates, key=lambda e: e.date)
        evict(lambda e, o=oldest: e is o)

    by_month: dict[str, list[tuple[str, Entry]]] = {}
    for heading, e in moved:
        by_month.setdefault(e.date.strftime("%Y-%m"), []).append((heading, e))

    for month, items in sorted(by_month.items()):
        path = ARCHIVE_DIR / f"CONTINUITY-{month}.md"
        arch = (
            parse(path.read_text(encoding="utf-8"))
            if path.exists()
            else Doc([f"# Meridian Continuity Archive {month}\n\n> 从 `.agent/CONTINUITY.md` 原样移出的条目，只追加。\n\n"], [])
        )
        for heading, e in items:
            arch.section(heading).entries.append(e)
        for s in arch.sections:
            s.entries.sort(key=lambda e: e.date or dt.date.min)
        print(f"{'would move' if dry_run else 'moved'} {len(items):>3} -> {path.relative_to(ROOT)}")
        if not dry_run:
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(arch.render(), encoding="utf-8")

    if not dry_run and moved:
        tmp = HOT.with_suffix(".md.tmp")
        tmp.write_text(doc.render(), encoding="utf-8")
        tmp.replace(HOT)
    print(f"CONTINUITY.md: {size(doc) / 1024:.1f} KiB (target {target / 1024:.0f} KiB)")
    return 0 if size(doc) <= DEFAULT_BUDGET else 1


def check(budget: int) -> int:
    doc = parse(HOT.read_text(encoding="utf-8"))
    total = size(doc)
    long = [e for s in doc.sections for e in s.entries if len(e.text.encode()) > LONG_ENTRY]
    print(f"CONTINUITY.md: {total / 1024:.1f} KiB (budget {budget / 1024:.0f} KiB), "
          f"{sum(len(s.entries) for s in doc.sections)} entries")
    for e in long:
        print(f"  long entry ({len(e.text.encode())} > {LONG_ENTRY} bytes): {e.lines[0][:80].rstrip()}")
    if total > budget:
        print("over budget: run `mise run continuity-archive`", file=sys.stderr)
    if long:
        print("long entries: shorten them, details belong in commits or the wiki", file=sys.stderr)
    return 1 if total > budget or long else 0


def main() -> int:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = p.add_subparsers(dest="cmd", required=True)
    a = sub.add_parser("archive")
    a.add_argument("--days", type=int, default=DEFAULT_DAYS)
    a.add_argument("--target", type=int, default=DEFAULT_TARGET)
    a.add_argument("--only", metavar="TEXT")
    a.add_argument("--dry-run", action="store_true")
    c = sub.add_parser("check")
    c.add_argument("--budget", type=int, default=DEFAULT_BUDGET)
    args = p.parse_args()
    if args.cmd == "archive":
        return archive(args.days, args.target, args.dry_run, args.only)
    return check(args.budget)


if __name__ == "__main__":
    sys.exit(main())
