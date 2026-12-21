#!/usr/bin/env bash
# End-to-end check of `dirtrace serve`: a folder with two repositories, a fake
# Claude Code transcript and a fake opencode store, then the MCP tools and web routes.
set -euo pipefail
BIN=${BIN:-$(cd "$(dirname "$0")/.." && pwd)/target/release/dirtrace}
T=$(mktemp -d); trap 'kill $PID 2>/dev/null || true; rm -rf "$T"' EXIT
PORT=${PORT:-$((20000 + RANDOM % 20000))}
R="$T/repos"
mkdir -p "$R/alpha/src" "$R/beta" "$T/claude/projects/x" "$T/oc/storage/session/p" "$T/oc/storage/message/ses_1" "$T/oc/storage/part/msg_1"
cd "$R/alpha" && git init -q && printf 'target/\n' > .gitignore
printf 'pub fn add(a: i32, b: i32) -> i32 { a + b }\n' > src/lib.rs
git add -A && git -c user.email=t@t -c user.name=t commit -qm init
cd "$R/beta" && git init -q && printf 'def f(x):\n    return x\n' > main.py
cd "$T"
R=$(cd "$R" && pwd -P)

CLAUDE_CONFIG_DIR="$T/claude" OPENCODE_DATA_DIR="$T/oc" "$BIN" serve "$R" --store "$T/s.dirtrace" --addr 127.0.0.1:$PORT --poll-secs 0.5 >"$T/out.log" 2>&1 &
PID=$!
for _ in $(seq 50); do curl -sf "http://127.0.0.1:$PORT/api/summary" >/dev/null && break; sleep 0.1; done
sleep 1

# File changes, including an ignored build folder in one repository.
printf 'pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\npub fn sub(a: i32, b: i32) -> i32 { a - b }\n' > "$R/alpha/src/lib.rs"
mkdir -p "$R/alpha/target" && echo junk > "$R/alpha/target/out.o"
echo 'print(1)' > "$R/beta/new.py"

# Claude Code transcript (timestamps now, so after the store was created).
now() { date -u +%Y-%m-%dT%H:%M:%S.%3NZ; }
cat > "$T/claude/projects/x/s1.jsonl" <<J
{"type":"assistant","timestamp":"$(now)","cwd":"$R/alpha","sessionId":"cc-1","message":{"id":"msg_a","model":"claude-test","usage":{"input_tokens":5,"output_tokens":120,"cache_read_input_tokens":12000,"cache_creation_input_tokens":800},"content":[{"type":"tool_use","id":"tu_1","name":"Read","input":{"file_path":"$R/alpha/src/lib.rs"}}]}}
{"type":"user","timestamp":"$(now)","cwd":"$R/alpha","sessionId":"cc-1","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu_1","content":"$(printf 'x%.0s' $(seq 800))"}]}}
{"type":"assistant","timestamp":"$(now)","cwd":"$R/alpha","sessionId":"cc-1","message":{"id":"msg_b","model":"claude-test","usage":{"input_tokens":7,"output_tokens":60,"cache_read_input_tokens":12800,"cache_creation_input_tokens":300},"content":[]}}
J
# opencode (JSON file layout).
MS=$(($(date +%s) * 1000))
echo "{\"id\":\"ses_1\",\"directory\":\"$R/beta\"}" > "$T/oc/storage/session/p/ses_1.json"
echo "{\"id\":\"msg_1\",\"role\":\"assistant\",\"modelID\":\"oc-model\",\"time\":{\"created\":$MS,\"completed\":$((MS+900))},\"tokens\":{\"input\":900,\"output\":40,\"reasoning\":0,\"cache\":{\"read\":5000,\"write\":0}}}" > "$T/oc/storage/message/ses_1/msg_1.json"
echo "{\"type\":\"tool\",\"tool\":\"read\",\"callID\":\"call_1\",\"state\":{\"status\":\"completed\",\"input\":{\"filePath\":\"$R/beta/main.py\"},\"output\":\"def f(x): return x\",\"time\":{\"start\":$((MS+100)),\"end\":$((MS+150))}}}" > "$T/oc/storage/part/msg_1/prt_1.json"
sleep 5

mcp() { curl -sf -X POST "http://127.0.0.1:$PORT/mcp" -H 'Content-Type: application/json' -d "$1"; }
call() { mcp "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"$1\",\"arguments\":$2}}"; }
fail() { echo "FAIL: $*"; echo "--- server log"; cat "$T/out.log"; exit 1; }

mcp '{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}' | grep -q '"name":"dirtrace"' || fail initialize
[ "$(curl -s -o /dev/null -w '%{http_code}' -X POST "http://127.0.0.1:$PORT/mcp" -d '{"jsonrpc":"2.0","method":"notifications/initialized"}')" = 202 ] || fail notification
mcp '{"jsonrpc":"2.0","id":2,"method":"tools/list"}' | python3 -c 'import json,sys; n=[t["name"] for t in json.load(sys.stdin)["result"]["tools"]]; assert {"activity","timeline","file_history","change","mark","compare","measure"} <= set(n), n' || fail tools/list

A=$(call activity '{}')
echo "$A" | python3 -c '
import json,sys
s=json.load(sys.stdin)["result"]["structuredContent"]
assert s["requests"]==3, s["requests"]
assert s["tokens"]["context_total"]==5+12000+800+7+12800+300+900+5000, s["tokens"]
agents=sorted(x["agent"] for x in s["sessions"]); assert agents==["claude-code","opencode"], agents
files={f["path"]:f for f in s["files"]}
assert files["alpha/src/lib.rs"]["reads"]==1 and files["alpha/src/lib.rs"]["read_tokens_est"]==200, files["alpha/src/lib.rs"]
assert files["alpha/src/lib.rs"]["changes_recorded"]>=1
assert files["beta/main.py"]["reads"]==1
assert "beta/new.py" in files
assert not any(p.startswith("alpha/target") for p in files), list(files)
' || { echo "$A"; fail activity; }

call timeline '{"kinds":["tool"]}' | grep -q '"tool":"Read"' || fail timeline
call file_history '{"path":"lib.rs"}' | grep -q '"kind":"modify"' || fail file_history
call measure '{"path":"alpha"}' | grep -q 'call_graph_depth' || fail measure
call mark '{"text":"checkpoint"}' | grep -q '"marked":"checkpoint"' || fail mark
SEQ=$(call timeline '{"kinds":["modify"]}' | python3 -c 'import json,sys; print(json.load(sys.stdin)["result"]["structuredContent"]["events"][-1]["seq"])')
call change "{\"seq\":$SEQ}" | grep -q 'pub fn sub' || fail change
curl -sf "http://127.0.0.1:$PORT/" | grep -q 'dirtrace live' || fail dashboard
curl -sf "http://127.0.0.1:$PORT/replay" | grep -q 'dirtrace replay' || fail replay
[ "$(curl -s -o /dev/null -w '%{http_code}' -H 'Origin: http://evil.example' "http://127.0.0.1:$PORT/api/summary")" = 403 ] || fail origin

kill -INT $PID; wait $PID || true
grep -q '"kind":"session_end"' "$T/s.dirtrace/events.jsonl" || fail "no clean stop"
# Re-import finds nothing new (dedup by source id).
CLAUDE_CONFIG_DIR="$T/claude" OPENCODE_DATA_DIR="$T/oc" "$BIN" import --store "$T/s.dirtrace" 2>&1 | grep -q 'imported 0' || fail reimport
echo "serve smoke test passed"
