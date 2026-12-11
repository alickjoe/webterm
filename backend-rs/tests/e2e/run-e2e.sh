#!/usr/bin/env bash
# Differential + migration end-to-end test of the Rust backend against the
# legacy TypeScript backend, using a real OpenSSH server.
#
#   1. Runs scenario.mjs against both backends (fresh DBs) and diffs transcripts.
#   2. Migration: TS writes data -> Rust reads it and writes more -> TS reads
#      that back (rollback safety), all on one shared data volume.
#
# Usage: backend-rs/tests/e2e/run-e2e.sh
# Env:   RS_IMAGE / TS_IMAGE to use prebuilt images; DOCKER_BUILD_ARGS for
#        extra `docker build` flags (e.g. --secret id=cacert,src=...).
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../../.." && pwd)"
RS_IMAGE="${RS_IMAGE:-webterm-backend-rs:e2e}"
TS_IMAGE="${TS_IMAGE:-webterm-backend-ts:e2e}"
NODE_IMAGE="${NODE_IMAGE:-node:20}"
SSHD_IMAGE="${SSHD_IMAGE:-lscr.io/linuxserver/openssh-server:latest}"
NET="webterm-e2e-$$"
WORK="$(mktemp -d)"
OUT="${E2E_OUT:-$HERE/out}"
mkdir -p "$OUT"
CONTAINERS=()
VOLUMES=()

cleanup() {
  for c in "${CONTAINERS[@]}"; do docker rm -f "$c" >/dev/null 2>&1 || true; done
  for v in "${VOLUMES[@]}"; do docker volume rm "$v" >/dev/null 2>&1 || true; done
  docker network rm "$NET" >/dev/null 2>&1 || true
  rm -rf "$WORK"
}
trap cleanup EXIT

log() { printf '\n\033[1;34m== %s\033[0m\n' "$*"; }

if [[ -z "${SKIP_BUILD:-}" ]]; then
  log "Building images"
  # shellcheck disable=SC2086
  docker build -q ${DOCKER_BUILD_ARGS:-} -t "$RS_IMAGE" "$ROOT/backend-rs" >/dev/null
  docker build -q -t "$TS_IMAGE" "$ROOT/backend" >/dev/null
fi

docker network create "$NET" >/dev/null

log "Starting OpenSSH server"
ssh-keygen -q -t rsa -b 2048 -m PEM -N '' -C e2e -f "$WORK/id_rsa"
chmod 644 "$WORK/id_rsa"
SSHD="e2e-sshd-$$"
CONTAINERS+=("$SSHD")
docker run -d --name "$SSHD" --network "$NET" --network-alias sshd \
  -e PUID=1000 -e PGID=1000 -e USER_NAME=tester -e USER_PASSWORD=testpass \
  -e PASSWORD_ACCESS=true -e PUBLIC_KEY="$(cat "$WORK/id_rsa.pub")" \
  "$SSHD_IMAGE" >/dev/null

runner() {
  docker run --rm --network "$NET" -u "$(id -u):$(id -g)" -e HOME=/tmp \
    -v "$HERE:/e2e:ro" -v "$WORK:/work" \
    -e SSH_KEY_FILE=/work/id_rsa -e STATE_DIR=/work \
    "$NODE_IMAGE" "$@"
}

wait_tcp() { # host port
  runner node -e "
    const net = require('net'); const end = Date.now() + 60000;
    (function tryOnce() {
      const s = net.connect($2, '$1', () => { s.destroy(); process.exit(0); });
      s.on('error', () => Date.now() > end ? process.exit(1) : setTimeout(tryOnce, 500));
    })();"
}

wait_health() { # base url
  runner node -e "
    const end = Date.now() + 60000;
    (async function loop() {
      try { if ((await fetch('$1/api/health')).ok) process.exit(0); } catch {}
      if (Date.now() > end) process.exit(1);
      setTimeout(loop, 300);
    })();"
}

wait_tcp sshd 2222
# sshd accepts TCP before the user/keys are provisioned
sleep 3

start_backend() { # name image volume
  CONTAINERS+=("$1")
  docker run -d --name "$1" --network "$NET" \
    -e NODE_ENV=production -e PORT=3000 \
    -e MASTER_SECRET=e2e-master-secret-0123456789abcdef -e JWT_SECRET=e2e-jwt-secret \
    -e MAX_SESSIONS_PER_USER=2 -e ROCKSDB_PATH=/app/data/rocksdb \
    -v "$3:/app/data" "$2" >/dev/null
  wait_health "http://$1:3000" || { docker logs "$1"; return 1; }
}

stop_backend() { docker stop -t 15 "$1" >/dev/null; docker rm "$1" >/dev/null; }

# Volume names are deterministic so cleanup can track them; `$(new_volume ..)`
# runs in a subshell, where appending to VOLUMES would be lost.
vol_name() { echo "webterm-e2e-$1-$$"; }
new_volume() { docker volume create "$(vol_name "$1")" >/dev/null; vol_name "$1"; }
VOLUMES+=("$(vol_name ts)" "$(vol_name rs)" "$(vol_name mig)")

status=0

log "Differential run: TypeScript backend"
start_backend "e2e-ts-$$" "$TS_IMAGE" "$(new_volume ts)"
runner node /e2e/scenario.mjs "http://e2e-ts-$$:3000" full >"$OUT/ts.json" || { echo "TS scenario checks failed"; status=1; }
stop_backend "e2e-ts-$$"

log "Differential run: Rust backend"
start_backend "e2e-rs-$$" "$RS_IMAGE" "$(new_volume rs)"
runner node /e2e/scenario.mjs "http://e2e-rs-$$:3000" full >"$OUT/rs.json" || { echo "Rust scenario checks failed"; status=1; }
docker logs "e2e-rs-$$" >"$OUT/rs.log" 2>&1 || true
stop_backend "e2e-rs-$$"

log "Transcript diff (TS vs Rust)"
if diff -u "$OUT/ts.json" "$OUT/rs.json" >"$OUT/diff.txt"; then
  echo "identical ($(grep -c '"name"' "$OUT/rs.json") records)"
else
  cat "$OUT/diff.txt"
  status=1
fi

log "Migration: TS -> Rust -> TS on one volume"
MIG="$(new_volume mig)"
start_backend "e2e-mig1-$$" "$TS_IMAGE" "$MIG"
runner node /e2e/scenario.mjs "http://e2e-mig1-$$:3000" seed fromts >/dev/null
stop_backend "e2e-mig1-$$"

start_backend "e2e-mig2-$$" "$RS_IMAGE" "$MIG"
runner node /e2e/scenario.mjs "http://e2e-mig2-$$:3000" verify fromts >"$OUT/mig-rs-verify.json" || { echo "Rust failed to read TS data"; status=1; }
runner node /e2e/scenario.mjs "http://e2e-mig2-$$:3000" seed fromrs >/dev/null
stop_backend "e2e-mig2-$$"

start_backend "e2e-mig3-$$" "$TS_IMAGE" "$MIG"
runner node /e2e/scenario.mjs "http://e2e-mig3-$$:3000" verify fromrs >"$OUT/mig-ts-verify.json" || { echo "TS failed to read Rust data"; status=1; }
runner node /e2e/scenario.mjs "http://e2e-mig3-$$:3000" verify fromts >/dev/null || { echo "TS lost its own data"; status=1; }
stop_backend "e2e-mig3-$$"

if [[ $status -eq 0 ]]; then log "E2E PASSED"; else log "E2E FAILED"; fi
exit $status
