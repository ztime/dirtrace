#!/usr/bin/env bash
# End-to-end check: record a scripted "agent session", then verify log, diff, checkout and resume.
# Usage: tests/smoke.sh [path/to/dirtrace]   (defaults to target/release/dirtrace)
set -euo pipefail
B=$(realpath "${1:-target/release/dirtrace}")
W=$(mktemp -d); trap 'rm -rf "$W"' EXIT
cd "$W"; mkdir -p demo/src
printf 'target/\n*.log\n' > demo/.gitignore
printf 'fn main() {}\n' > demo/src/main.rs
export DIRTRACE_STORE="$W/demo.dirtrace"

"$B" record demo -q 2>/dev/null & RP=$!; sleep 1
"$B" mark "turn 1"
printf 'pub fn add(a: i32, b: i32) -> i32 { a + b }\n' > demo/src/lib.rs; sleep 0.4
printf 'mod lib;\nfn main() {}\n' > demo/src/main.rs; sleep 0.4
echo ignored > demo/build.log; sleep 0.3
mv demo/src/lib.rs demo/src/math.rs; sleep 0.4
printf 'tmp' > demo/x.tmp && mv demo/x.tmp demo/README.md; sleep 0.4
rm demo/README.md; sleep 0.4
kill -INT $RP; wait $RP

log=$("$B" log)
echo "$log"
grep -q 'mark   "turn 1"' <<<"$log"
grep -q 'create src/lib.rs' <<<"$log"
grep -q 'modify src/main.rs' <<<"$log"
grep -q 'rename src/lib.rs → src/math.rs' <<<"$log"
grep -q 'delete README.md' <<<"$log"
! grep -q 'build.log' <<<"$log"
grep -q '+mod lib;' <<<"$("$B" show "$(grep -m1 'modify src/main.rs' <<<"$log" | sed 's/^#\([0-9]*\).*/\1/')")"
"$B" checkout -o co
diff -r --exclude=build.log demo co
echo offline >> demo/src/main.rs
timeout -s INT 1 "$B" record demo -q 2>/dev/null || true
"$B" log | grep -q 'modify src/main.rs  +1 -0'
"$B" html -o r.html 2>/dev/null && grep -q '"events"' r.html
echo "smoke: OK"
