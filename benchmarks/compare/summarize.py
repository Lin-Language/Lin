#!/usr/bin/env python3
"""Summarise a compare.sh results file relative to Lin.

Usage: summarize.py results/<label>.txt

Prints, per language, the geometric mean of (language ms / Lin ms) over all
workloads and excluding pipeline and parallel (ratio > 1 means slower than
Lin), and the workloads on which each language is faster than Lin.
"""
import math
import sys

EXCLUDED = {"pipeline", "parallel"}


def parse(path):
    langs, rows = None, {}
    with open(path, encoding="utf-8") as f:
        for line in f:
            if line.startswith("#") or not line.strip():
                continue
            parts = line.split()
            if parts[0] == "workload":
                langs = parts[1:]
            elif langs and not set(parts[0]) <= {"-"}:
                rows[parts[0]] = dict(zip(langs, parts[1:]))
    return langs, rows


def num(cell):
    return float(cell) if cell is not None and cell.replace(".", "", 1).isdigit() else None


def geomean(xs):
    return math.exp(sum(math.log(x) for x in xs) / len(xs))


def main():
    langs, rows = parse(sys.argv[1])
    print(f"{'lang':8} {'geomean/lin all':>16} {'(n)':>4} {'excl pipeline,parallel':>23} {'(n)':>4}")
    for lang in langs:
        if lang == "lin" or all(num(c.get(lang)) is None for c in rows.values()):
            continue
        out = []
        for skip in (set(), EXCLUDED):
            ratios = []
            for wl, cells in rows.items():
                a, b = num(cells.get(lang)), num(cells.get("lin"))
                if wl not in skip and a and b:
                    ratios.append(a / b)
            out.append((geomean(ratios), len(ratios)) if ratios else (float("nan"), 0))
        print(f"{lang:8} {out[0][0]:16.2f} {out[0][1]:4d} {out[1][0]:23.2f} {out[1][1]:4d}")
    print()
    for lang in langs:
        if lang == "lin" or all(num(c.get(lang)) is None for c in rows.values()):
            continue
        wins = []
        for wl, cells in rows.items():
            a, b = num(cells.get(lang)), num(cells.get("lin"))
            if a and b and a < b:
                wins.append(f"{wl} ({a:.0f} vs {b:.0f})")
        print(f"{lang} faster than lin: {', '.join(wins) if wins else 'none'}")


main()
