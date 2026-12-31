#!/usr/bin/env python3
"""Rebuilds the four benchmark feeds from their public sources.

    python3 -I feeds.py [--out DIR] [--feeds gtfs,tfl,gb,de]

gtfs  GB rail                     gb-transit
tfl   GB rail and TfL             gb-transit
gb    GB rail, TfL and buses      gb-transit and the Bus Open Data Service
de    Germany                     gtfs.de free feed

Each feed is an unpacked GTFS folder under DIR (default: data beside this script). Downloads are
kept in DIR/downloads and are not fetched again. The bus and German feeds are cut down to the
day before, the day of and the day after the service date; gtfsmerge (from npm, installed under
DIR/tools) joins buses to rail and adds walks of up to 100 m.

The publishers move their feeds on, so the default dates stop working: pass --service-date,
--merge-date and --gb-release together.
"""

import argparse
import collections
import csv
import datetime
import io
import pathlib
import shutil
import subprocess
import urllib.request
import zipfile

GB_TRANSIT = "https://github.com/planarnetwork/gb-transit/releases/download"
BODS = "https://data.bus-data.dft.gov.uk/timetable/download/gtfs-file/all/"
GERMANY = "https://download.gtfs.de/germany/free/latest.zip"
GTFSMERGE = "gtfsmerge@4.4.0"

READ = ["stops.txt", "trips.txt", "stop_times.txt", "calendar.txt", "calendar_dates.txt", "transfers.txt"]


def options():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    here = pathlib.Path(__file__).resolve().parent
    parser.add_argument("--out", type=pathlib.Path, default=here / "data")
    parser.add_argument("--feeds", default="gtfs,tfl,gb,de")
    parser.add_argument("--service-date", default="20270112", help="the day the benchmark asks about")
    parser.add_argument("--merge-date", default="20261230", help="gtfsmerge drops services ended before it")
    parser.add_argument("--gb-release", default="feed-2026-12-30", help="gb-transit release tag")
    parser.add_argument("--bods-url", default=BODS)
    parser.add_argument("--germany-url", default=GERMANY)
    parser.add_argument("--node-memory-mb", type=int, default=100_000, help="heap limit for gtfsmerge")
    return parser.parse_args()


def download(url, path):
    if path.exists():
        return path
    print(f"downloading {url}", flush=True)
    path.parent.mkdir(parents=True, exist_ok=True)
    part = path.with_suffix(".part")
    request = urllib.request.Request(url, headers={"User-Agent": "trex-bench"})
    with urllib.request.urlopen(request) as response, open(part, "wb") as out:
        shutil.copyfileobj(response, out, 1 << 20)
    part.rename(path)
    return path


def unpack(archive, folder):
    """Writes the files the benchmark reads, and no others."""
    folder.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(archive) as source:
        for name in READ:
            with source.open(name) as file, open(folder / name, "wb") as out:
                shutil.copyfileobj(file, out, 1 << 20)
    print(f"wrote {folder}", flush=True)


def rows(archive, name):
    return csv.DictReader(io.TextIOWrapper(archive.open(name), "utf-8-sig", newline=""))


def services_on(archive, dates):
    """The services that run on any of the dates."""
    running = [set() for _ in dates]
    days = [datetime.datetime.strptime(d, "%Y%m%d").strftime("%A").lower() for d in dates]
    for row in rows(archive, "calendar.txt"):
        for services, date, day in zip(running, dates, days):
            if row[day] == "1" and row["start_date"] <= date <= row["end_date"]:
                services.add(row["service_id"])
    if "calendar_dates.txt" in archive.namelist():
        for row in rows(archive, "calendar_dates.txt"):
            for services, date in zip(running, dates):
                if row["date"] == date:
                    change = services.add if row["exception_type"] == "1" else services.discard
                    change(row["service_id"])
    return set().union(*running)


def is_bus(route_type):
    return route_type == 3 or 200 <= route_type < 300 or 700 <= route_type < 900


def trim(source, target, dates, buses_only):
    """Writes a zip of the source's trips running on the dates."""
    if target.exists():
        return target
    print(f"trimming {source.name} to {', '.join(dates)}", flush=True)
    part = target.with_suffix(".part")
    with zipfile.ZipFile(source) as archive, zipfile.ZipFile(part, "w", zipfile.ZIP_DEFLATED, compresslevel=1) as out:
        names = archive.namelist()
        services = services_on(archive, dates)
        routes = {
            row["route_id"]
            for row in rows(archive, "routes.txt")
            if not buses_only or is_bus(int(row["route_type"]))
        }
        counts = collections.Counter()

        def copy(name, keep=lambda row, column: True):
            if name not in names:
                return
            reader = csv.reader(io.TextIOWrapper(archive.open(name), "utf-8-sig", newline=""))
            header = next(reader)
            column = {title: i for i, title in enumerate(header)}
            with io.TextIOWrapper(out.open(name, "w", force_zip64=True), "utf-8", newline="") as file:
                writer = csv.writer(file, lineterminator="\n")
                writer.writerow(header)
                for row in reader:
                    if keep(row, column):
                        counts[name] += 1
                        writer.writerow(row)

        trips = set()

        def runs(row, column):
            if row[column["service_id"]] not in services or row[column["route_id"]] not in routes:
                return False
            trips.add(row[column["trip_id"]].encode())
            return True

        copy("trips.txt", runs)
        copy("agency.txt")
        copy("stops.txt")
        copy("routes.txt", lambda row, column: row[column["route_id"]] in routes)
        for name in ("calendar.txt", "calendar_dates.txt"):
            copy(name, lambda row, column: row[column["service_id"]] in services)
        copy("transfers.txt")
        copy("feed_info.txt")

        # Too long to parse as CSV: trip_id is the first column.
        with io.BufferedReader(archive.open("stop_times.txt"), 1 << 22) as lines:
            with out.open("stop_times.txt", "w", force_zip64=True) as file:
                header = lines.readline()
                if not header.lstrip(b"\xef\xbb\xbf").startswith(b"trip_id,"):
                    raise SystemExit("stop_times.txt does not start with trip_id")
                file.write(header)
                for line in lines:
                    if line[: line.index(b",")].strip(b'"') in trips:
                        file.write(line)
    part.rename(target)
    print(f"  {counts['trips.txt']} trips kept", flush=True)
    return target


def merge(args, inputs, target, extra=()):
    if target.exists():
        return target
    tools = args.out / "tools"
    script = tools / "node_modules" / "gtfsmerge" / "bin" / "gtfsmerge.sh"
    if not script.exists():
        subprocess.run(["npm", "install", "--prefix", str(tools), "--ignore-scripts", GTFSMERGE], check=True)
    part = target.with_name(f"part-{target.name}")
    command = ["node", f"--max-old-space-size={args.node_memory_mb}", str(script.resolve())]
    command += ["--transfer-distance", "0.1", "--date-filter", args.merge_date, *extra]
    command += [str(path.resolve()) for path in [*inputs, part]]
    subprocess.run(command, check=True)
    part.rename(target)
    return target


def main():
    args = options()
    args.out.mkdir(parents=True, exist_ok=True)
    downloads = args.out / "downloads"
    day = datetime.datetime.strptime(args.service_date, "%Y%m%d")
    dates = [(day + datetime.timedelta(offset)).strftime("%Y%m%d") for offset in (-1, 0, 1)]
    release = f"{GB_TRANSIT}/{args.gb_release}"

    def published(name):
        return download(f"{release}/{name}", downloads / name)

    wanted = args.feeds.split(",")
    unknown = set(wanted) - {"gtfs", "tfl", "gb", "de"}
    if unknown:
        raise SystemExit(f"unknown feeds: {', '.join(sorted(unknown))}")
    if "gtfs" in wanted:
        unpack(published("gtfs.zip"), args.out / "gtfs")
    if "tfl" in wanted:
        unpack(published("gtfs-rail-and-tfl.zip"), args.out / "tfl")
    if "gb" in wanted:
        bods = download(args.bods_url, downloads / "bods.zip")
        buses = trim(bods, downloads / f"bus-{args.service_date}.zip", dates, buses_only=True)
        merged = merge(args, [published("gtfs-rail-and-tfl.zip"), buses], downloads / f"gb-{args.service_date}.zip")
        unpack(merged, args.out / "gb")
    if "de" in wanted:
        germany = download(args.germany_url, downloads / "germany.zip")
        trimmed = trim(germany, downloads / f"germany-{args.service_date}.zip", dates, buses_only=False)
        merged = merge(args, [trimmed], downloads / f"de-{args.service_date}.zip", ["--ruler-latitude", "51"])
        unpack(merged, args.out / "de")


if __name__ == "__main__":
    main()
