#!/usr/bin/env python3
"""Seed fuzz/corpus/TARGET with every `-- in/*.cue --` section of the
conformance and bench corpora (sections over 64 KiB are left out).

Usage: python3 fuzz/seed.py [TARGET ...]   (default: every target)
"""

import hashlib
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TARGETS = sys.argv[1:] or ["parse", "eval", "export_roundtrip", "format_idempotent"]
SECTION = re.compile(r"^-- in/(.+?\.cue) --$\n(.*?)(?=^-- |\Z)", re.M | re.S)

seeds = set()
for corpus in ("tests/conformance/cases", "tests/bench/cases"):
    for f in (ROOT / corpus).rglob("*.txtar"):
        for _, body in SECTION.findall(f.read_text()):
            if len(body) <= 65536:
                seeds.add(body)
for target in TARGETS:
    out = ROOT / "fuzz/corpus" / target
    out.mkdir(parents=True, exist_ok=True)
    for body in seeds:
        (out / hashlib.sha1(body.encode()).hexdigest()).write_text(body)
print(f"seed.py: {len(seeds)} seeds for {', '.join(TARGETS)}")
