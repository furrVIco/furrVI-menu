"""List shop native sites first observed during a chosen outfit-change window."""
import argparse
import collections
import json
import re
from datetime import time
from pathlib import Path


def clock(value):
    try:
        return time.fromisoformat(value)
    except ValueError as error:
        raise argparse.ArgumentTypeError(str(error)) from error


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("log", type=Path)
    parser.add_argument("native_table", type=Path)
    parser.add_argument("start", type=clock, help="Log timestamp when the outfit change began")
    parser.add_argument("end", type=clock, help="Log timestamp when the outfit change finished")
    args = parser.parse_args()
    if args.end < args.start:
        parser.error("The capture window must start and end on the same log date")

    database = json.loads(args.native_table.read_text(encoding="utf-8-sig"))["natives"]
    names = {int(entry['rva'], 16): name for name, entry in database.items()
             if isinstance(entry, dict) and entry.get('rva')}
    pattern = re.compile(r"^\[([\d:.]+)\].* wardrobe shop site ([A-F\d]+) handler RVA ([A-F\d]+) argc (\d+) retc (\d+)")
    prior = set()
    first_seen = collections.defaultdict(list)
    for line in args.log.read_text(encoding="utf-8-sig", errors="replace").splitlines():
        match = pattern.match(line)
        if not match:
            continue
        timestamp, site, rva, argc, retc = match.groups()
        timestamp = clock(timestamp)
        key = (int(site, 16), int(rva, 16), int(argc), int(retc))
        if timestamp < args.start:
            prior.add(key)
        elif timestamp <= args.end and key not in prior:
            first_seen[key[1]].append((timestamp, key[0], key[2], key[3]))
            prior.add(key)
    if not first_seen:
        print("No new shop sites captured in this interval.")
    for rva, calls in sorted(first_seen.items(), key=lambda pair: pair[1][0][0]):
        name = names.get(rva, "(unmapped)")
        sites = ", ".join(f"{stamp} {site:X} ({argc}/{retc})" for stamp, site, argc, retc in calls)
        print(f"{rva:08X} {name} {sites}")


if __name__ == "__main__":
    main()
