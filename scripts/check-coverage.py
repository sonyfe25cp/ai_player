#!/usr/bin/env python3
"""Gate an llvm-cov JSON report on strictly more than 70% line coverage.

The report is generated for the complete target's project sources. This
script does not exclude files, recalculate scopes, or round the percentage.
"""
import json
import sys
from pathlib import Path

def check(path: Path) -> bool:
    report = json.loads(path.read_text(encoding="utf-8"))
    data = report["data"]
    if len(data) != 1:
        raise ValueError("expected one llvm-cov aggregate")
    lines = data[0]["totals"]["lines"]
    count, covered = lines["count"], lines["covered"]
    if type(count) is not int or type(covered) is not int or not 0 <= covered <= count or count == 0:
        raise ValueError("invalid or empty line coverage")
    passed = covered * 100 > count * 70
    print(f"Line coverage: {covered}/{count} = {covered * 100 / count:.4f}% | {'PASS' if passed else 'FAIL'} (> 70%)")
    # Show actionable gaps even when the gate fails. This ranking does not
    # change the aggregate or exclude any code from the total.
    gaps = []
    for item in data[0].get("files", []):
        stats = item["summary"]["lines"]
        if stats["count"] <= stats["covered"]:
            continue
        path = item["filename"].replace("\\", "/")
        label = path[path.rfind("/src/") + 1:] if "/src/" in path else Path(path).name
        gaps.append((stats["count"] - stats["covered"], label, stats["covered"], stats["count"]))
    if gaps:
        print("Largest uncovered source line counts:")
        for missing, label, hit, total in sorted(gaps, reverse=True)[:15]:
            print(f"  {label}: {hit}/{total} ({missing} uncovered)")
    return passed

if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit("usage: check-coverage.py REPORT.json")
    sys.exit(0 if check(Path(sys.argv[1])) else 1)
