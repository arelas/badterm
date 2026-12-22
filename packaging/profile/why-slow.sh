#!/bin/bash
# For somebody whose BadTerm looks slow on their own Mac. Run it in Terminal:
#
#     bash why-slow.sh
#
# It opens BadTerm. Call the BBS, go to where it lags, press Return in Terminal, and click back on BadTerm's window. Ten
# seconds later it writes one file, BadTerm-why-slow.txt, on the Desktop. Nothing is sent anywhere: read it, then pass it on.
#
# What the file holds, and all it holds:
#   - the Mac's model, chip, and macOS version; the screen's rate, and whether Low Power Mode is on
#   - BadTerm's version, and the CPU it and the window server used in each of ten seconds
#   - macOS's `sample` of BadTerm: which of its functions ran for ten seconds (names of functions, no contents)
#   - with a BadTerm that has BADTERM_TRACE: the times packets came in, frames were drawn, and pictures were on the screen,
#     and the times (not the names) of key presses. Before it, 1.2.3 and older: how many frames it drew, and what they cost
# Not in it: what the BBS sent, what was typed, passwords, addresses, or the name of your home folder.
set -u
APP=${BADTERM_APP:-/Applications/BadTerm.app}; BIN="$APP/Contents/MacOS/badterm"; OUT=${OUT:-$HOME/Desktop/BadTerm-why-slow.txt}
[ -x "$BIN" ] || { echo "BadTerm is not at $APP. Say where: BADTERM_APP=/path/to/BadTerm.app bash why-slow.sh"; exit 1; }
pgrep -x badterm >/dev/null && { echo "Quit BadTerm first, then run this again."; exit 1; }
D=$(mktemp -d); NEW=0; grep -q BADTERM_TRACE "$BIN" && NEW=1
# The older one says its frames in its log, and is kept out of App Nap while it does.
if [ $NEW = 1 ]; then VAR="BADTERM_TRACE=$D/trace.txt"; else VAR=BADTERM_STATS=1; fi
open -n -a "$APP" --env "$VAR" --env RUST_LOG=info ${ARGS:+--args $ARGS}
echo "BadTerm is open. Call the BBS and go to where it lags."
echo "Then press Return here and click back on BadTerm's window at once."
if [ -n "${WAIT:-}" ]; then sleep "$WAIT"; else read -r _; fi
PID=$(pgrep -nx badterm); [ -z "$PID" ] && { echo "BadTerm is not running."; exit 1; }
sleep 3; echo "Measuring for ten seconds..."
BEGAN=$(date '+%Y-%m-%d %H:%M:%S')
sample "$PID" 10 -file "$D/sample.txt" >/dev/null 2>&1 & S=$!
WS=$(pgrep -x WindowServer | head -1)
for _ in 1 2 3 4 5 6 7 8 9 10; do echo "$(ps -o time= -p "$PID") $(ps -o time= -p "$WS")"; sleep 1; done > "$D/cpu.txt"
wait $S; ENDED=$(date '+%Y-%m-%d %H:%M:%S')
{
  echo "== the Mac"; sysctl -n hw.model machdep.cpu.brand_string; sw_vers -productVersion
  system_profiler SPDisplaysDataType 2>/dev/null | grep -E "Resolution|Refresh|UI Looks|Display Type"
  pmset -g | grep -i lowpower
  echo "== BadTerm"; defaults read "$APP/Contents/Info" CFBundleShortVersionString 2>/dev/null
  echo "== CPU time so far, each second: BadTerm, then the window server"; cat "$D/cpu.txt"
  if [ $NEW = 1 ]; then
    echo "== the last 30 s of times (packaging/profile/paint.py reads them)"
    tail -n 20000 "$D/trace.txt" | grep -E '^[A-Z]( -?[0-9.]+)+( [a-z]+)?$'
  else
    echo "== frames"
    # Only the lines that count frames, of the seconds measured.
    LOG="${LOGFILE:-$HOME/Library/Application Support/dev.Bad-Cluster.BadTerm/logs/badterm.log}"
    awk -v a="$BEGAN" -v b="$ENDED" '{ t = $1 " " $2 } t >= a && t <= b' "$LOG" 2>/dev/null | grep -oE "(stats|measuring): .*"
  fi
  echo "== sample"; cat "$D/sample.txt"
} | sed "s#$HOME#~#g; s#/Users/[^/ ]*#~#g" > "$OUT"
echo "Written: $OUT"
