"""Reads `simctl list devices available -j` and prints the UDID of the iPhone to test on.

Takes the newest iOS that the selected Xcode supports, and there the plain "iPhone NN" with the
highest number, because the large models only make the tests slower.
"""
import json
import re
import sys


def version(text):
    return tuple(int(x) for x in re.findall(r"\d+", text)[:2])


def pick(devices, sdk):
    best = None
    for runtime, entries in devices.items():
        found = re.search(r"\.iOS-(\d+-\d+)", runtime)
        if not found or version(found[1]) > version(sdk):
            continue
        for d in entries:
            name = d["name"]
            if not name.startswith("iPhone") or not d.get("isAvailable", True):
                continue
            plain = re.fullmatch(r"iPhone (\d+)", name)
            rank = (version(found[1]), bool(plain), int(plain[1]) if plain else 0, name)
            if best is None or rank > best[0]:
                best = (rank, d["udid"], f"{name}, iOS {found[1].replace('-', '.')}")
    return best


if __name__ == "__main__":
    choice = pick(json.load(sys.stdin)["devices"], sys.argv[1])
    if choice is None:
        sys.exit(f"no available iPhone simulator for iOS {sys.argv[1]} or older")
    print(f"testing on {choice[2]}", file=sys.stderr)
    print(choice[1])
