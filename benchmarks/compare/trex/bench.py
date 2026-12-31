#!/usr/bin/env python3
"""Builds the three T-REX versions, checks that they agree, and times them.

    python3 bench.py [feed folder] [--queries N] [--runs R] [--repeat N]

The default feed is data/gtfs (GB rail), fetched with feeds.py if it is missing. Every count and
checksum of every stage and query must be the same in all runs, or the script fails. Times are
the best of the repeats. Pin the script with taskset to time on chosen cores.
"""

import argparse
import os
import pathlib
import signal
import subprocess
import sys
import tempfile
import time

HERE = pathlib.Path(__file__).resolve().parent
REPO = HERE.parents[2]
BUILD = HERE / "build"
HUGE_PAGES = "glibc.malloc.hugetlb=1"
# Some glibc versions ignore the tunable in about half of the processes. A program meant to run on
# huge pages is restarted if it holds this much memory and none of it in huge pages.
HUGE_PAGES_DUE_KB = 100_000
ATTEMPTS = 20
STAGES = ["LOAD", "TRANSFERS", "PARTITION", "RANKS", "OVERLAYS"]
# Fields of an output line that are not part of the answer.
NOT_ANSWERS = {"ms", "us", "threads", "peak_mb", "bytes"}


def options():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("feed", nargs="?", type=pathlib.Path, default=HERE / "data" / "gtfs")
    parser.add_argument("--date", default="20270112")
    parser.add_argument("--levels", type=int, help="default: 10 for gb and de, otherwise 5")
    parser.add_argument("--threads", type=int, default=min(16, len(os.sched_getaffinity(0))), help="for the setup stages")
    parser.add_argument("--queries", type=int, default=100, help="per query set; at most 1000 run as ranges")
    parser.add_argument("--runs", type=int, default=2, help="timed passes over the queries in each program run")
    parser.add_argument("--repeat", type=int, default=1, help="program runs, alternating between the versions")
    parser.add_argument("--ranges", default="all", choices=["off", "2h", "day", "all"])
    parser.add_argument("--versions", default="rust,node,lin")
    args = parser.parse_args()
    if args.levels is None:
        args.levels = 10 if args.feed.name in ("gb", "de") else 5
    return args


def run(command, **kwargs):
    print("+", " ".join(map(str, command)), file=sys.stderr, flush=True)
    return subprocess.run(command, check=True, **kwargs)


def build_step(command, **kwargs):
    """Runs a build, showing what it printed only if it fails."""
    try:
        run(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, **kwargs)
    except subprocess.CalledProcessError as error:
        print(error.stdout, file=sys.stderr)
        raise


def build(versions):
    """The command of each column of the table, with the environment it adds."""
    columns = {}
    if "rust" in versions:
        flags = f"-C target-cpu=native {os.environ.get('RUSTFLAGS', '')}"
        manifest, target = HERE / "rust" / "Cargo.toml", HERE / "rust" / "target"
        build_step(["cargo", "build", "--release", "--manifest-path", manifest, "--target-dir", target],
                   env={**os.environ, "RUSTFLAGS": flags})
        rust = [target / "release" / "bench"]
        tunables = ":".join(filter(None, [os.environ.get("GLIBC_TUNABLES"), HUGE_PAGES]))
        columns["rust"] = (rust, {})
        columns["rust huge"] = (rust, {"GLIBC_TUNABLES": tunables})
    if "node" in versions:
        columns["node"] = (["node", HERE / "node" / "src" / "bench.ts"], {})
    if "lin" in versions:
        target = REPO / "target"
        packages = [arg for name in ("lin-runtime", "lin-runtime-shared", "lin") for arg in ("-p", name)]
        build_step(["cargo", "build", "--release", "--target-dir", target, *packages], cwd=REPO)
        BUILD.mkdir(exist_ok=True)
        binary = BUILD / "trex-lin"
        build_step([target / "release" / "lin", "build", HERE / "lin" / "src" / "bench.lin", "-o", binary], cwd=REPO)
        columns["lin"] = ([binary], {})
    return columns


def memory(pid):
    """Resident and huge-page memory of a process in kB; zeros where Linux does not say."""
    try:
        lines = pathlib.Path(f"/proc/{pid}/smaps_rollup").read_text().splitlines()[1:]
        fields = dict(line.split(":", 1) for line in lines)
        return int(fields["Rss"].split()[0]), int(fields["AnonHugePages"].split()[0])
    except (OSError, KeyError, ValueError):
        return 0, 0


def timed_run(command, environment, huge_pages):
    """The output of one program run, and whether it held huge pages where they were asked for."""
    attempts = ATTEMPTS if huge_pages else 1
    for attempt in range(1, attempts + 1):
        print("+", " ".join(map(str, command)), file=sys.stderr, flush=True)
        with tempfile.TemporaryFile("w+") as output:
            process = subprocess.Popen(command, env={**os.environ, **environment}, stdout=output, text=True)
            held = False
            while process.poll() is None:
                if huge_pages and not held:
                    resident, huge = memory(process.pid)
                    held = huge > 0
                    if not held and resident > HUGE_PAGES_DUE_KB and attempt < attempts:
                        process.kill()
                        break
                time.sleep(0.02)
            if process.wait() == 0:
                output.seek(0)
                return output.read(), held or not huge_pages
            if process.returncode != -signal.SIGKILL or attempt == attempts:
                raise subprocess.CalledProcessError(process.returncode, command)


def parse(output):
    """(label, time, answers) for each line."""
    for line in output.splitlines():
        words = line.split()
        if not words or words[0] == "MEMORY":
            continue
        fields = dict(word.split("=", 1) for word in words[1:])
        label = " ".join([words[0], *(fields.pop(key) for key in ("set", "range", "algorithm") if key in fields)])
        time = float(fields["ms" if "ms" in fields else "us"])
        yield label, time, {key: value for key, value in fields.items() if key not in NOT_ANSWERS}


def measure(args, columns):
    arguments = [args.feed.resolve(), "--date", args.date, "--levels", args.levels, "--threads", args.threads,
                 "--queries", args.queries, "--runs", args.runs, "--ranges", args.ranges]
    arguments = [str(argument) for argument in arguments]
    times, answers, differences, without = {}, {}, [], set()
    for repeat in range(args.repeat):
        order = list(columns) if repeat % 2 == 0 else list(columns)[::-1]
        for name in order:
            command, environment = columns[name]
            output, held = timed_run([*command, *arguments], environment, name == "rust huge")
            if not held:
                without.add(name)
            for label, time, found in parse(output):
                times[label, name] = min(time, times.get((label, name), time))
                first, expected = answers.setdefault(label, (name, found))
                if found != expected:
                    differences.append(f"{label}: {name} gives {found}, {first} gives {expected}")
    for label in answers:
        differences += [f"{label}: missing from {name}" for name in columns if (label, name) not in times]
    return times, list(answers), differences, without


def table(columns, times, labels):
    def section(title, chosen, scale, digits):
        if not chosen:
            return
        print(f"\n{title:36}" + "".join(f"{name:>12}" for name in columns))
        for label in chosen:
            cells = (times.get((label, name)) for name in columns)
            print(f"{label:36}" + "".join(f"{'-':>12}" if t is None else f"{t / scale:12.{digits}f}" for t in cells))

    def queries(kind, of_range=None):
        chosen = [label for label in labels if label.split()[0] == kind]
        return [label for label in chosen if of_range is None or label.split()[2] == of_range]

    section("Full-day ranges, ms per query", queries("RANGE", "day"), 1000, 2)
    section("Two-hour ranges, ms per query", queries("RANGE", "2h"), 1000, 2)
    section("Single queries, us per query", queries("QUERY"), 1, 1)
    section("Setup, ms", [label for label in labels if label in STAGES], 1, 1)


def main():
    args = options()
    versions = args.versions.split(",")
    if not (args.feed / "stop_times.txt").exists():
        if args.feed != HERE / "data" / "gtfs":
            raise SystemExit(f"{args.feed} is not an unpacked GTFS folder")
        run([sys.executable, "-I", HERE / "feeds.py", "--feeds", "gtfs"])
    columns = build(versions)
    times, labels, differences, without = measure(args, columns)
    table(columns, times, labels)
    print(f"\nfeed={args.feed.name} levels={args.levels} threads={args.threads} queries={args.queries} "
          f"runs={args.runs} repeat={args.repeat} load={os.getloadavg()[0]:.1f}")
    for name in without:
        print(f"the {name} column is NOT on huge pages: a run held none")
    if differences:
        print("\nTHE VERSIONS DIFFER", *differences, sep="\n")
        raise SystemExit(1)
    print(f"all {len(labels)} stages and query sets agree")


if __name__ == "__main__":
    main()
