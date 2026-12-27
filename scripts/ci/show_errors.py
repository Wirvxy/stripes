"""Pulls the errors out of a long build log and turns the first ones into GitHub annotations."""
import os
import re
import sys

ERROR = re.compile(
    r"(\berror: |\berror\[E\d+\]|fatal error|Fatal error|\*\* [A-Z ]+ FAILED \*\*|Undefined symbol"
    r"|symbol\(s\) not found|Failing tests:|Testing failed|failed on '|Test Case .* failed|panicked at)"
)
PLACE = re.compile(r"^(/?[^:\s][^:]*):(\d+)(?::(\d+))?: (?:fatal )?error: (.*)$")
CONTEXT = 3
MAX_ERRORS = 60
TAIL = 40


def main(path):
    with open(path, encoding="utf-8", errors="replace") as f:
        lines = [line.rstrip() for line in f]
    root = os.getcwd().replace("\\", "/") + "/"
    seen, notes = set(), []
    for i, line in enumerate(lines):
        if not ERROR.search(line) or line in seen:
            continue
        seen.add(line)
        if len(seen) > MAX_ERRORS:
            print("... more errors in the uploaded log")
            break
        print("\n".join(x.replace(root, "") for x in lines[i : i + 1 + CONTEXT]))
        place = PLACE.match(line)
        if place and len(notes) < 10:
            file, row, _, text = place.groups()
            notes.append(f"::error file={file.replace(root, '')},line={row}::{text}")
    if not seen:
        print(f"No line looks like an error. Last {TAIL} lines:")
        print("\n".join(lines[-TAIL:]))
    print("\n".join(notes))


main(sys.argv[1])
