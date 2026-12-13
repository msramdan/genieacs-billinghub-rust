#!/usr/bin/env bash
# Head-to-head benchmark: BillingHub ACS (Rust) vs GenieACS 1.2.x, on the same machine, same CPU budget.
#   ./bench/run-in-docker.sh rust       -> bench/results/rust/summary.jsonl
#   ./bench/run-in-docker.sh genieacs   -> bench/results/genieacs/summary.jsonl
# The ACS under test (incl. MongoDB for GenieACS) is pinned to CPUs $ACS_CPUS; simulator + this runner to $SIM_CPUS.
# CPU is measured from the containers' cgroup counters (cpuacct.usage) per phase, memory as the summed VmRSS of
# every process in the containers - no polling sampler, so measuring does not steal CPU from the ACS.
# Requires images: bhacs:bench (Dockerfile.dist), bench-genieacs:1.2.16 (bench/genieacs.Dockerfile), mongo:7.
set -uo pipefail
STACK="${1:?rust|genieacs}"
ACS_CPUS="${ACS_CPUS:-0,1}"
SIM_CPUS="${SIM_CPUS:-2,3}"
N="${N:-2000}"                     # simulated ONTs
RUST_IMG="${RUST_IMG:-bhacs:bench}"
GENIE_IMG="${GENIE_IMG:-bench-genieacs:1.2.16}"
export MSYS_NO_PATHCONV=1
cd "$(dirname "$0")"
HERE="${HOST_BENCH_DIR:-$(pwd -W 2>/dev/null || pwd)}"   # bench dir as the Docker host sees it (bind mounts)
OUT="results/$STACK"; mkdir -p "$OUT"; : > "$OUT/summary.jsonl"
NET=bench
NBI=http://acs:7557
log() { printf '\n== %s  %s\n' "$(date +%T)" "$*"; }
rec() { echo "$1" | tee -a "$OUT/summary.jsonl"; }
now_ms() { date +%s%3N; }
num() { sed 's/[^0-9-]//g'; }

# inside run-in-docker.sh the runner sits on the bench network with python3: no container per call
if [ -n "${IN_BENCH:-}" ]; then
  py() { python3 "$PWD/nbi_bench.py" "$@"; }
  PUT_DIR="$PWD"
else
  py() { docker run --rm --network $NET --cpuset-cpus "$SIM_CPUS" -v "$HERE:/b:ro" python:3.12-slim python /b/nbi_bench.py "$@"; }
  PUT_DIR=/b
fi

CONTAINERS="acs"; [ "$STACK" = genieacs ] && CONTAINERS="acs mongo"
# CPU nanoseconds used so far by the whole stack (cgroup v1 cpuacct, falls back to v2 cpu.stat)
cpu_ns() {
  local t=0 c v
  for c in $CONTAINERS; do
    v=$(docker exec "$c" sh -c 'cat /sys/fs/cgroup/cpuacct/cpuacct.usage 2>/dev/null || awk "/usage_usec/{print \$2*1000}" /sys/fs/cgroup/cpu.stat')
    t=$(( t + ${v%.*} ))
  done
  echo $t
}
# resident memory of every process in a container (MiB) - docker stats under-reports on WSL2
rss() { docker exec "$1" sh -c 'cat /proc/[0-9]*/status 2>/dev/null' | awk '/^VmRSS/{s+=$2} END{printf "%.1f", s/1024}'; }
mem_json() { local j="\"acs_rss_mib\":$(rss acs)"; [ "$STACK" = genieacs ] && j="$j,\"mongo_rss_mib\":$(rss mongo)"; echo "$j"; }
# phase accounting: begin; ... ; usage -> "wall_ms","cpu_s","cpu_pct" (100% = all ACS cores busy)
begin() { P_T0=$(now_ms); P_C0=$(cpu_ns); }
usage() {
  local t1 c1; t1=$(now_ms); c1=$(cpu_ns)
  awk -v w=$(( t1 - P_T0 )) -v c=$(( c1 - P_C0 )) -v n="$(echo "$ACS_CPUS" | tr ',' '\n' | wc -l)" \
    'BEGIN{printf "\"wall_ms\":%d,\"cpu_s\":%.2f,\"cpu_pct\":%.1f", w, c/1e9, (c/1e9)/(w/1000)/n*100}'
}

cleanup() { docker rm -f acs mongo sim >/dev/null 2>&1; }
cleanup
docker network create $NET >/dev/null 2>&1
trap cleanup EXIT INT TERM

start_sim() { # count interval prefix
  docker rm -f sim >/dev/null 2>&1
  docker run -d --name sim --network $NET --cpuset-cpus "$SIM_CPUS" --ulimit nofile=65536:65536 --entrypoint cpe-sim "$RUST_IMG" \
    --acs http://acs:7547/ --cr-host sim --cr-port 20000 --count "$1" --interval "$2" --prefix "$3" >/dev/null
}
sim_last() { docker logs sim 2>&1 | grep '^t=' | tail -1; }

# ---- 0. start + idle footprint
log "start $STACK"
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
  py put $NBI /provisions/inform "$PUT_DIR/genieacs-inform.js" >/dev/null
  py put $NBI /presets/inform "$PUT_DIR/genieacs-preset.json" >/dev/null
fi
rec "{\"phase\":\"startup\",\"ready_ms\":$(( READY - T0 ))}"
sleep 15
begin; sleep 10
rec "{\"phase\":\"idle\",$(usage),$(mem_json)}"

# ---- 1. onboarding storm: N new ONTs (BOOTSTRAP) at ~1000/s
log "onboarding $N ONTs"
begin
start_sim "$N" 60 BENCH
until [ "$(py count $NBI | num)" -ge "$N" ] 2>/dev/null; do
  sleep 0.2
  [ $(( $(now_ms) - P_T0 )) -gt 300000 ] && { echo "onboarding timeout"; break; }
done
rec "{\"phase\":\"onboard\",\"devices\":$(py count $NBI | num),$(usage),$(mem_json),\"sim\":\"$(sim_last)\"}"

# ---- 2. full parameter discovery: refreshObject on the whole tree for every ONT (queued, runs on next inform)
log "full discovery via NBI refreshObject"
sleep 5
begin
rec "$(py queue $NBI 20 '{"name":"refreshObject","objectName":"InternetGatewayDevice"}' | sed 's/^{/{"phase":"discovery_queue",/')"
until [ "$(py tasks $NBI | num)" = 0 ]; do
  sleep 0.5
  [ $(( $(now_ms) - P_T0 )) -gt 600000 ] && { echo "discovery timeout"; break; }
done
rec "{\"phase\":\"discovery\",\"tasks_left\":$(py tasks $NBI | num),$(usage),$(mem_json),\"sim\":\"$(sim_last)\"}"

# ---- 3. NBI with N devices in the database (sim keeps running to answer connection requests)
log "NBI tests"
sleep 5
for t in "lookup 2000 20" "list 300 10" "summon 300 10"; do
  set -- $t
  begin
  R=$(py "$1" $NBI "$2" "$3")
  rec "$(echo "$R" | sed "s/^{/{\"phase\":\"nbi_$1\",$(usage),/")"
done

# ---- 4. storage
if [ "$STACK" = rust ]; then
  rec "{\"phase\":\"storage\",\"bytes\":$(docker exec acs sh -c 'cat /data/acs.db /data/acs.db-wal 2>/dev/null | wc -c')}"
else
  rec "{\"phase\":\"storage\",\"mongo\":$(docker exec mongo mongosh --quiet genieacs --eval 'const s=db.stats(); print(JSON.stringify({data:s.dataSize,index:s.indexSize,storage:s.storageSize}))')}"
fi

# ---- 5. sustained inform load at rising rates (N ONTs, interval I -> N/I sessions/s)
for I in 10 5 2; do
  log "inform load: $N ONTs every ${I}s (~$((N / I))/s)"
  start_sim "$N" "$I" BENCH
  sleep 10                      # let the initial BOOTSTRAP wave pass
  S0=$(sim_last); begin
  sleep 30
  M=$(mem_json)
  rec "{\"phase\":\"load\",\"offered_per_s\":$((N / I)),$(usage),$M,\"sim_start\":\"$S0\",\"sim_end\":\"$(sim_last)\"}"
done
docker rm -f sim >/dev/null 2>&1
log "done -> $OUT"
