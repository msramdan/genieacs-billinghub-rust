#!/usr/bin/env bash
# Run bench/run.sh from a Linux container (docker CLI + python3) so the measuring side is light and
# identical on Windows/macOS/Linux hosts. Usage: ./bench/run-in-docker.sh rust|genieacs
set -euo pipefail
export MSYS_NO_PATHCONV=1
cd "$(dirname "$0")"
HOST_DIR="$(pwd -W 2>/dev/null || pwd)"
docker network create bench >/dev/null 2>&1 || true
docker run --rm --name bench-runner --network bench --cpuset-cpus "${SIM_CPUS:-2,3}" \
  -v //var/run/docker.sock:/var/run/docker.sock -v "$HOST_DIR:/bench" \
  -e HOST_BENCH_DIR="$HOST_DIR" -e IN_BENCH=1 -e N="${N:-2000}" -e ACS_CPUS="${ACS_CPUS:-0,1}" -e SIM_CPUS="${SIM_CPUS:-2,3}" \
  docker:27-cli sh -c 'apk add -q bash python3 coreutils >/dev/null && bash /bench/run.sh "$0"' "$1"
