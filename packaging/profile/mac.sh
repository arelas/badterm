#!/bin/bash
# What BadTerm costs on a Mac, measured on the runner: the board's front door (its ANSi/iCE selector animation, ~120 frames a
# second from 20 s in) played at its own times from a local server, BadTerm in a throwaway --config folder, its CPU and the
# window server's each second (from `ps` CPU times), BadTerm's own frame costs (BADTERM_STATS, which also keeps it out of App
# Nap), and eight seconds of macOS's `sample` profile.
# $1 = the badterm binary; $2 = a label; the window in points: $3 x $4; $5 = 1 to start maximized; $6 = settings lines (TOML);
# $7 = more of BadTerm's environment, as NAME=value words (BADTERM_GPU=0: the CPU draws; BADTERM_GPU_CHECK=1: both, compared).
# The board: PLAYFROM (s, default 20: what comes before goes at once), PLAYSPEED (default 1), PLAYHOLD (s, the line held after),
# PLAYJITTER ("5-20": each packet so many ms late), PLAYREC (another recording). TRACED: the seconds paint.py sums up;
# SOUND=n: sound files are sent as it plays, to a BadTerm that holds n of them already (mksound.py; none is played);
# UPLOADS=file: when, and how large; UPLOADS=list: none, but the BBS asks for a list of those held; UPLOADS=load: puts sounds in slots.
# NOSTATS=1: without BADTERM_STATS, so nothing keeps it out of App Nap (BADTERM_AWAKE in $7 says how much to); NOSAMPLE=1: no `sample`.
# KEEP=1: the trace itself in the log (xz, base64).
set -u
BIN=$1; LABEL=$2; W=${3:-1440}; H=${4:-900}; MAX=${5:-0}; EXTRA=${6:-}; ENVS=${7:-}
HERE=$(cd "$(dirname "$0")" && pwd); D=$(mktemp -d); PORT=$((47000 + RANDOM % 1000))
mkdir -p "$D/conf"
MAXIMIZED=false; [ "$MAX" = 1 ] && MAXIMIZED=true
printf 'version = 1\nsplash = false\ncheck_updates = false\n%s\n\n[window]\nwidth = %s\nheight = %s\nmaximized = %s\n' \
  "$EXTRA" "$W" "$H" "$MAXIMIZED" > "$D/conf/settings.toml"
printf 'version = 1\ndefaults_offered = ["telnet://vortexbbs.com:23"]\n' > "$D/conf/dialer.toml"
gunzip -c "$HERE/${PLAYREC:-board.rec.gz}" > "$D/board.rec"
[ -n "${SOUND:-}" ] && mv "$D/board.rec" "$D/still.rec" &&
  python3 "$HERE/mksound.py" "$D/still.rec" "$D/board.rec" "${PLAYFROM:-20}" "$D/conf/cache/bbs/127.0.0.1_$PORT" "$SOUND" \
    $(case "${UPLOADS:-}" in "" | list | load) echo "${UPLOADS:-}" ;; *) echo "$HERE/$UPLOADS" ;; esac)
# From 20 s in: what comes before is sent at once, then ~37 s at the board's own 120 frames a second.
python3 "$HERE/play.py" "$PORT" "$D/board.rec" "${PLAYFROM:-20}" "${PLAYSPEED:-1}" "${PLAYHOLD:-15}" "${PLAYJITTER:-}" > "$D/play.log" 2>&1 & PLAY=$!
sleep 0.5
# Started as the owner starts it, as an app by LaunchServices (`open`): an app's own scheduling and its window in front, not
# a child of the runner's background service. Its log is the --config folder's; LSEnvironment sets BADTERM_STATS.
A="$D/BadTerm.app"; mkdir -p "$A/Contents/MacOS"; cp "$BIN" "$A/Contents/MacOS/badterm"
STATS="<key>BADTERM_STATS</key><string>1</string>"; [ -n "${NOSTATS:-}" ] && STATS=""
MORE=""; for e in $ENVS; do MORE="$MORE<key>${e%%=*}</key><string>${e#*=}</string>"; done
cat > "$A/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>badterm</string>
<key>CFBundleIdentifier</key><string>dev.badcluster.badterm.profile</string>
<key>CFBundleName</key><string>BadTerm</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>NSHighResolutionCapable</key><true/>
<key>LSEnvironment</key><dict>$STATS<key>BADTERM_TRACE</key><string>$D/trace.txt</string><key>RUST_LOG</key><string>info</string>$MORE</dict>
</dict></plist>
PLIST
codesign -s - --force "$A" >/dev/null 2>&1
open -n -F -a "$A" --args --config "$D/conf" "raw://127.0.0.1:$PORT"
for i in $(seq 1 20); do APP=$(pgrep -n -f "$A/Contents/MacOS/badterm"); [ -n "$APP" ] && break; sleep 0.25; done
[ -z "$APP" ] && { echo "== $LABEL: BadTerm did not start"; kill $PLAY; exit 0; }
WS=$(pgrep -x WindowServer | head -1)
cputime() { ps -o time= -p "$1" 2>/dev/null | awk -F: '{ s = 0; for (i = 1; i <= NF; i++) s = s * 60 + $i; printf "%.2f", s }'; }
sleep 4
echo "== $LABEL"
[ -n "${PLAYSPEED:-}${PLAYFROM:-}" ] && echo "the board: from ${PLAYFROM:-20} s at ${PLAYSPEED:-1}x speed"
echo "settings: $(tr '\n' ' ' < "$D/conf/settings.toml") ${ENVS:+ environment: $ENVS}"
echo "process: $(ps -o pid=,pri=,ni=,stat= -p $APP)  (priority, nice, state)"
# CPU % each second: the CPU seconds used in that second (Activity Monitor's measure), BadTerm then the window server.
: > "$D/cpu.txt"
a0=$(cputime $APP); w0=$(cputime "$WS"); t0=$(python3 -c 'import time; print(time.time())')
for i in $(seq 1 20); do
  sleep 1
  a1=$(cputime $APP); w1=$(cputime "$WS"); t1=$(python3 -c 'import time; print(time.time())')
  python3 -c "import sys; a0,a1,w0,w1,t0,t1=map(float,sys.argv[1:]); d=t1-t0; print(f'{(a1-a0)/d*100:.1f} {(w1-w0)/d*100:.1f}')" \
    "$a0" "$a1" "${w0:-0}" "${w1:-0}" "$t0" "$t1" >> "$D/cpu.txt"
  a0=$a1; w0=$w1; t0=$t1
done
echo "at the end: $(ps -o pri=,ni=,stat= -p $APP)  (priority, nice, state)"
[ -z "${NOSAMPLE:-}" ] && sample $APP 8 -file "$D/sample.txt" >/dev/null 2>&1
kill $APP $PLAY 2>/dev/null; wait 2>/dev/null
sleep 0.5
LOG="$D/conf/logs/badterm.log"
python3 "$HERE/sum.py" "$D/cpu.txt" "$LOG"
grep "pictures against" "$LOG" | sed -E "s/^[0-9-]+ [0-9:]+ +//" | tail -4
grep -E "measuring:|window:|drawn on the|GPU|ERROR|WARN|panick" "$LOG" | grep -v "pictures against" | sed -E "s/^[0-9-]+ [0-9:]+ +//" | head -12
python3 "$HERE/screen_state.py"
python3 "$HERE/paint.py" "$D/trace.txt" ${TRACED:-4 23}
[ -z "${NOSAMPLE:-}" ] && python3 "$HERE/sample.py" "$D/sample.txt" 8
[ -n "${KEEP:-}" ] && { echo "trace64 ${LABEL%% *}"; xz -9c "$D/trace.txt" | base64 | fold -w 4000; echo "trace64 end"; }
grep "^play:" "$D/play.log" | head -${PLAYLINES:-8}
[ -n "${SOUND:-}" ] && echo "sound files held at the end: $(ls "$D/conf/cache/bbs/127.0.0.1_$PORT" | wc -l) in $(ls "$D/conf/cache/bbs" | wc -l) folder"
rm -rf "$D"
