#!/bin/bash
# What BadTerm costs on a Mac, measured on the runner: the board's front door (its ANSi/iCE selector animation) played at its own times
# from a local server, BadTerm in a throwaway --config folder, CPU every second, BadTerm's own frame costs (BADTERM_STATS), and ten
# seconds of macOS's `sample` profile, the heaviest paths printed. $1 = the badterm binary; $2 = a label; the window in points: $3 x $4.
set -u
BIN=$1; LABEL=$2; W=${3:-1440}; H=${4:-900}
HERE=$(cd "$(dirname "$0")" && pwd); D=$(mktemp -d); PORT=$((47000 + RANDOM % 1000))
mkdir -p "$D/conf"
printf 'version = 1\nsplash = false\ncheck_updates = false\n\n[window]\nwidth = %s\nheight = %s\n' "$W" "$H" > "$D/conf/settings.toml"
printf 'version = 1\ndefaults_offered = ["telnet://vortexbbs.com:23"]\n' > "$D/conf/dialer.toml"
gunzip -c "$HERE/board.rec.gz" > "$D/board.rec"
python3 "$HERE/play.py" "$PORT" "$D/board.rec" 0 > "$D/play.log" 2>&1 & PLAY=$!
sleep 0.5
BADTERM_STATS=1 RUST_LOG=info "$BIN" --config "$D/conf" "raw://127.0.0.1:$PORT" > "$D/app.log" 2>&1 & APP=$!
sleep 6
echo "== $LABEL: the display: $(pmset -g 2>/dev/null | grep -E 'displaysleep|sleep ' | tr -s ' ' | tr '\n' ' ')"
echo "== $LABEL: the screen, 6 s in, in letters"
screencapture -x "$D/screen.png" 2>&1 | head -2
[ -s "$D/screen.png" ] && sips -s format bmp -z 50 160 "$D/screen.png" --out "$D/small.bmp" >/dev/null 2>&1 && python3 "$HERE/screen.py" "$D/small.bmp"
echo "== $LABEL: CPU % each second (ps), 24 s"
for i in $(seq 1 24); do ps -o %cpu= -p $APP 2>/dev/null | tr -d ' ' | tr '\n' ' '; sleep 1; done; echo
echo "== $LABEL: sample, 10 s"
sample $APP 10 -file "$D/sample.txt" >/dev/null 2>&1
kill $APP $PLAY 2>/dev/null; wait 2>/dev/null
echo "== $LABEL: BadTerm's frame costs"
grep "stats:" "$D/app.log" | sed 's/^.*stats: //' | head -40
grep -v "stats:" "$D/app.log" | head -15
echo "== $LABEL: heaviest at the top of the stack"
awk '/Sort by top of stack/{f=1} f' "$D/sample.txt" | head -45
echo "== $LABEL: the call graph's heaviest paths"
awk '/Call graph:/{f=1} /Total number in stack/{f=0} f' "$D/sample.txt" | awk '$1+0 >= 40 || /Thread_/' | cut -c1-220 | head -160
rm -rf "$D"
