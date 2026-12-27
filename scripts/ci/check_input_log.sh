#!/usr/bin/env bash
# Checks that what the UI test did on the simulator reached the (mock) PC.
# Usage: check_input_log.sh LOGFILE
source "$(dirname "$0")/lib.sh"

log="$1"
failed=0
expect() { # expect WHAT REGEX
  if grep -Eq "$2" "$log"; then
    echo "ok       $1"
  else
    echo "MISSING  $1"
    failed=1
  fi
}

[ -f "$log" ] || die "the mock PC wrote no log"
expect "the app connected" '^connected$'
expect "the cursor moved" '^move [0-9]+ [0-9]+$'
expect "left button pressed" '^event [0-9]+ kind=1 code=0 '
expect "left button released" '^event [0-9]+ kind=2 code=0 '
expect "right button pressed" '^event [0-9]+ kind=1 code=1 '
expect "right button released" '^event [0-9]+ kind=2 code=1 '

# Characters arrive as UTF-16 units: h = 104, i = 105, in the order they were typed.
typed="$(sed -n 's/^event [0-9]* kind=6 code=\([0-9]*\) .*/\1/p' "$log" | tr '\n' ' ')"
case " $typed" in
  *" 104 105 "*) echo "ok       typed h, i" ;;
  *) echo "MISSING  typed h, i (character codes received: ${typed:-none})"; failed=1 ;;
esac

if [ "$failed" != 0 ]; then
  echo "Last lines of the input log:"
  tail -n 40 "$log"
  die "the PC did not receive all of the input"
fi
