"""Compare read-only wardrobe probes taken before and after a clothing change.

Matches are observations, not proof that an item is equipped. Pointer traversal
paths can change as the game allocates objects, so confirm a repeated result.
"""
import argparse
from collections import Counter
import json

parser = argparse.ArgumentParser()
parser.add_argument("before")
parser.add_argument("after")
parser.add_argument("--addresses", action="store_true", help="Compare absolute match addresses rather than traversal paths")
args = parser.parse_args()

def load(path):
    with open(path, encoding="utf-8") as source:
        data = json.load(source)
    if args.addresses and any("address" not in m for m in data["matches"]):
        parser.error("Both snapshots must contain match addresses")
    return data, Counter(((m["address"] if args.addresses else m["path"]), (0 if args.addresses else m["offset"]), m["item"], m["slot"], m["drawable"]) for m in data["matches"])

before, old = load(args.before)
after, new = load(args.after)
if before["pid"] != after["pid"] or before["root"] != after["root"]:
    print("WARNING: player process or root changed; pointer paths may not be comparable")
if before["pending"] or after["pending"]:
    print("WARNING: a probe reached its traversal limit; missing matches are inconclusive")
for label, difference in (("removed", old - new), ("added", new - old)):
    print(f"{label}: {sum(difference.values())}")
    for (path, offset, item, slot, drawable), count in sorted(difference.items()):
        print(f"  {path}+{offset:#x} item={item} slot={slot} drawable={drawable} count={count}")
