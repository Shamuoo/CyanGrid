#!/usr/bin/env bash
set -euo pipefail

WEB_URL="${CYANGRID_WEB_URL:-http://127.0.0.1:7422}"
TARGET="auto"

if [ $# -eq 0 ]; then
  echo "Usage: cyangrid-run [--all | --node <node_id>] <command...>"
  exit 1
fi

case "$1" in
  --all) TARGET="all"; shift ;;
  --node) TARGET="${2:?Missing node_id after --node}"; shift 2 ;;
esac

[ $# -eq 0 ] && { echo "Error: No command specified."; exit 1; }

PAYLOAD="$(python3 -c '
import json, os, shlex, sys
target = sys.argv[1]
cmd = " ".join(shlex.quote(a) for a in sys.argv[2:])
print(json.dumps({
    "name": "cli-run",
    "kind": "shell",
    "target": target,
    "cmd": cmd,
    "work_dir": os.getcwd()
}))
' "$TARGET" "$@")"

curl -fsS -X POST "${WEB_URL}/api/tasks" \
  -H "Content-Type: application/json" \
  -d "$PAYLOAD"
echo ""
