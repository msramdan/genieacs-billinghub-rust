#!/usr/bin/env bash
# Head-to-head benchmark: BillingHub ACS (Rust) vs GenieACS 1.2.x, on the same machine, same CPU budget.
#   ./bench/run.sh rust       -> bench/results/rust/
#   ./bench/run.sh genieacs   -> bench/results/genieacs/
# The ACS under test (incl. MongoDB for GenieACS) is pinned to CPUs $ACS_CPUS; simulator + NBI client to $SIM_CPUS.
# Requires: docker, images bhacs:bench (Dockerfile.dist), bench-genieacs:1.2.16 (bench/genieacs.Dockerfile), mongo:7.
set -uo pipefail
STACK="${1:?rust|genieacs}"
ACS_CPUS="${ACS_CPUS:-0,1}"
SIM_CPUS="${SIM_CPUS:-2,3}"
N="${N:-2000}"                     # simulated ONTs
RUST_IMG="${RUST_IMG:-bhacs:bench}"
GENIE_IMG="${GENIE_IMG:-bench-genieacs:1.2.16}"
export MSYS_NO_PATHCONV=1
cd "$(dirname "$0")"
HERE="$(pwd -W 2>/dev/null || pwd)"
OUT="results/$STACK"; mkdir -p "$OUT"; : > "$OUT/summary.jsonl"
NET=bench
NBI=http://acs:7557
log() { printf '\n== %s  %s\n' "$(date +%T)" "$*"; }
rec() { echo "$1" | tee -a "$OUT/summary.jsonl"; }
py() { docker run --rm --network $NET --cpuset-cpus "$SIM_CPUS" -v "$HERE:/b:ro" python:3.12-slim python /b/nbi_bench.py "$@"; }
now_ms() { date +%s%3N; }

cleanup() { docker rm -f acs mongo sim statsd >/dev/null 2>&1; }
cleanup
docker network create $NET >/dev/null 2>&1

# ---- resource sampler: docker stats -> stats.csv (epoch_ms,name,cpu%,mem); docker stats fails if any
# named container is missing, so only ask for the ones that exist right now
running() { docker ps --format '{{.Names}}' | grep -xE "${1:-acs|mongo|sim}"; }
( while true; do
    names=$(running)
    [ -n "$names" ] && docker stats --no-stream --format '{{.Name}},{{.CPUPerc}},{{.MemUsage}}' $names 2>/dev/null | sed "s/^/$(date +%s%3N),/"
    sleep 1
  done ) > "$OUT/stats.csv" &
SAMPLER=$!
trap 'kill $SAMPLER 2>/dev/null; cleanup' EXIT INT TERM
phase() { echo "$(now_ms),$1" >> "$OUT/phases.csv"; }
: > "$OUT/phases.csv"

start_sim() { # count interval prefix
  docker rm -f sim >/dev/null 2>&1
  docker run -d --name sim --network $NET --cpuset-cpus "$SIM_CPUS" --ulimit nofile=65536:65536 --entrypoint cpe-sim "$RUST_IMG" \
    --acs http://acs:7547/ --cr-host sim --cr-port 20000 --count "$1" --interval "$2" --prefix "$3" >/dev/null
}
sim_last() { docker logs sim 2>&1 | grep '^t=' | tail -1; }

# ---- 0. start + idle footprint
log "start $STACK"
phase start
T0=$(now_ms)
if [ "$STACK" = rust ]; then
  docker run -d --name acs --network $NET --cpuset-cpus "$ACS_CPUS" --ulimit nofile=65536:65536 \
    -v "$HERE/acs-bench.toml:/bench/acs.toml:ro" "$RUST_IMG" -c /bench/acs.toml >/dev/null
else
  docker run -d --name mongo --network $NET --cpuset-cpus "$ACS_CPUS" mongo:7 --quiet >/dev/null
  docker run -d --name acs --network $NET --cpuset-cpus "$ACS_CPUS" --ulimit nofile=65536:65536 "$GENIE_IMG" >/dev/null
fi
py wait $NBI >/dev/null
READY=$(now_ms)
if [ "$STACK" = genieacs ]; then   # stock-style inform provision: connection request credentials
  py put $NBI /provisions/inform /b/genieacs-inform.js >/dev/null
  py put $NBI /presets/inform /b/genieacs-preset.json >/dev/null
fi
rec "{\"phase\":\"startup\",\"ready_ms\":$(( READY - T0 ))}"
sleep 15
phase idle
rec "{\"phase\":\"idle_mem\",\"stats\":\"$(docker stats --no-stream --format '{{.Name}}={{.MemUsage}}' $(running 'acs|mongo') 2>/dev/null | tr '\n' ' ')\"}"

# ---- 1. onboarding storm: N new ONTs (BOOTSTRAP) at ~1000/s
log "onboarding $N ONTs"
phase onboard
T0=$(now_ms)
start_sim "$N" 60 BENCH
until [ "$(py count $NBI | sed 's/[^0-9-]//g')" -ge "$N" ] 2>/dev/null; do
  sleep 0.5
  [ $(( $(now_ms) - T0 )) -gt 300000 ] && { echo "onboarding timeout"; break; }
done
rec "{\"phase\":\"onboard\",\"devices\":$(py count $NBI | sed 's/[^0-9-]//g'),\"all_registered_ms\":$(( $(now_ms) - T0 )),\"sim\":\"$(sim_last)\"}"

# ---- 2. full parameter discovery: refreshObject on the whole tree for every ONT (queued, runs on next inform)
log "full discovery via NBI refreshObject"
sleep 5
phase discovery
T0=$(now_ms)
rec "$(py queue $NBI 20 '{"name":"refreshObject","objectName":"InternetGatewayDevice"}' | sed 's/^{/{"phase":"discovery_queue",/')"
until [ "$(py tasks $NBI | sed 's/[^0-9-]//g')" = 0 ]; do
  sleep 1
  [ $(( $(now_ms) - T0 )) -gt 600000 ] && { echo "discovery timeout"; break; }
done
rec "{\"phase\":\"discovery\",\"all_done_ms\":$(( $(now_ms) - T0 )),\"tasks_left\":$(py tasks $NBI | sed 's/[^0-9-]//g'),\"sim\":\"$(sim_last)\"}"

# ---- 3. NBI with N devices in the database (sim keeps running to answer connection requests)
log "NBI tests"
sleep 5
phase nbi
rec "$(py lookup $NBI 2000 20 | sed 's/^{/{"phase":"nbi_lookup",/')"
rec "$(py list $NBI 300 10 | sed 's/^{/{"phase":"nbi_list100",/')"
rec "$(py summon $NBI 300 10 | sed 's/^{/{"phase":"nbi_summon",/')"

# ---- 4. storage
phase storage
if [ "$STACK" = rust ]; then
  rec "{\"phase\":\"storage\",\"bytes\":$(docker exec acs sh -c 'cat /data/acs.db /data/acs.db-wal 2>/dev/null | wc -c')}"
else
  rec "{\"phase\":\"storage\",\"mongo\":$(docker exec mongo mongosh --quiet genieacs --eval 'const s=db.stats(); print(JSON.stringify({data:s.dataSize,index:s.indexSize,storage:s.storageSize}))')}"
fi

# ---- 5. sustained inform load at rising rates (N ONTs, interval I -> N/I sessions/s)
for I in 10 5 2; do
  log "inform load: $N ONTs every ${I}s (~$((N / I))/s)"
  phase "load_$I"
  start_sim "$N" "$I" BENCH
  sleep 45
  rec "{\"phase\":\"load\",\"offered_per_s\":$((N / I)),\"sim\":\"$(sim_last)\"}"
done
phase end
docker rm -f sim >/dev/null 2>&1
sleep 3
log "done -> $OUT"
