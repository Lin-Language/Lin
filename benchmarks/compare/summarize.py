#!/usr/bin/env python3
"""Summarise a compare.sh results file relative to Lin.

Usage: summarize.py results/<label>.txt [median]

Prints, per language, the geometric mean of (language ms / Lin ms) over all
workloads, excluding those below the 500 ms floor (pipeline, recursion), and
excluding those and parallel (ratio > 1 means slower than Lin), and the workloads
on which each language is faster than Lin.
"""
import math
import sys

BELOW_FLOOR = {"pipeline", "recursion"}
EXCLUSIONS = (("all", set()), ("excl below floor", BELOW_FLOOR), ("and parallel", BELOW_FLOOR | {"parallel"}))


def parse(path, median=False):
    langs, rows = None, {}
    in_median = False
    with open(path, encoding="utf-8") as f:
        for line in f:
            if line.startswith("# median"):
                in_median = True
                continue
            if line.startswith("#") or not line.strip() or in_median != median:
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
    langs, rows = parse(sys.argv[1], "median" in sys.argv[2:])
    print(f"{'lang':8}" + "".join(f" {name:>24}" for name, _ in EXCLUSIONS))
    for lang in langs:
        if lang == "lin" or all(num(c.get(lang)) is None for c in rows.values()):
            continue
        cols = []
        for _, skip in EXCLUSIONS:
            ratios = []
            for wl, cells in rows.items():
                a, b = num(cells.get(lang)), num(cells.get("lin"))
                if wl not in skip and a and b:
                    ratios.append(a / b)
            cols.append(f"{geomean(ratios):.2f} (n={len(ratios)})" if ratios else "n/a")
        print(f"{lang:8}" + "".join(f" {c:>24}" for c in cols))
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
