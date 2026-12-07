#!/usr/bin/env bash
# Usage: retranscribe.sh [--no-build] <audio-file> <language> [prompt-text]
#   language: ru | ru,en | auto | auto-translate  (exactly what the Enhance dialog sends)
# Runs the REAL app (built with --features e2e-harness) in a sandbox HOME, imports <audio-file> (symlinked, never
# modified) into a throw-away meeting, runs the real retranscription path (large-v3), prints Cyrillic stats.
# Output: $RUN_DIR/result.json (+ app.log). Reuses models from the real app-data dir via symlink.
set -uo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
BUILD=1; [ "${1:-}" = "--no-build" ] && { BUILD=0; shift; }
AUDIO="${1:?audio file}"; LANG_SPEC="${2:?language}"; PROMPT="${3:-}"
MODEL="${RT_MODEL:-large-v3}"
REAL_MODELS="$HOME/Library/Application Support/com.meetily.ai/models"
[ -f "$AUDIO" ] || { bad "no audio: $AUDIO"; exit 2; }
[ -f "$REAL_MODELS/ggml-$MODEL.bin" ] || { bad "missing model $REAL_MODELS/ggml-$MODEL.bin"; exit 2; }
# separate target dir so a running `tauri dev` is not disturbed
export CARGO_TARGET_DIR="$REPO_ROOT/target-e2e"
BIN="$CARGO_TARGET_DIR/debug/meetily"
RUN_DIR="${HARNESS_RUN_DIR:-$(new_run_dir retranscribe)}"; mkdir -p "$RUN_DIR"
if [ $BUILD -eq 1 ]; then
  log "building (separate target dir) -> $RUN_DIR/build.log"
  ( cd "$REPO_ROOT" && cargo build --features e2e-harness --bin meetily ) >"$RUN_DIR/build.log" 2>&1 || { bad "build failed, see $RUN_DIR/build.log"; exit 2; }
fi
ISO="$(mktemp -d /tmp/mtly-rt.XXXXXX)"; trap 'rm -rf "$ISO"' EXIT
APPDATA="$ISO/home/Library/Application Support/com.meetily.ai"; mkdir -p "$APPDATA/models" "$ISO/tmp" "$ISO/out"
ln -s "$REAL_MODELS/ggml-$MODEL.bin" "$APPDATA/models/ggml-$MODEL.bin"
python3 -I - "$ISO/out" "$AUDIO" "$LANG_SPEC" "$PROMPT" "$MODEL" >"$ISO/plan.json" <<'P'
import json, sys
out, audio, lang, prompt, model = sys.argv[1:6]
print(json.dumps({"out_dir": out, "meeting_name": "RT", "whisper_model": model, "language": lang,
                  "retranscribe": {"audio": audio, "language": lang, "prompt": prompt or None}}))
P
log "retranscribing '$AUDIO' lang=$LANG_SPEC (sandbox HOME)"
HOME="$ISO/home" TMPDIR="$ISO/tmp" MEETILY_E2E_PLAN="$ISO/plan.json" RUST_LOG="${RUST_LOG:-app_lib=info}" \
  "$BIN" >"$RUN_DIR/app.log" 2>&1
rc=$?
cp "$ISO/out/"*.json "$RUN_DIR/" 2>/dev/null
[ -f "$RUN_DIR/result.json" ] || { bad "no result (rc=$rc) see $RUN_DIR/app.log, $RUN_DIR/status.json"; exit 1; }
python3 -I - "$RUN_DIR/result.json" <<'P'
import json, sys
r = json.load(open(sys.argv[1]))
print(f"segments={r['segments']} cyrillic={r['cyrillic_segments']}  ({r['cyrillic_segments']*100//max(r['segments'],1)}%)")
print("\n".join(r["transcript"].split("\n")[:8]))
P
echo "result: $RUN_DIR/result.json"
