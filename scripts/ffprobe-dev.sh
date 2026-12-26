#!/bin/bash
# Dev-only ffprobe shim (MERIDIAN_FFPROBE_BIN in mise.toml): runs ffprobe inside the native-arch
# meridian-ffprobe-dev image with the local media roots mounted read-only at the same paths.
# Production images ship their own ffprobe and never use this script.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
image="${MERIDIAN_FFPROBE_IMAGE:-meridian-ffprobe-dev:latest}"

mounts=()
IFS=',' read -r -a roots <<< "${MERIDIAN_LOCAL_ROOTS:-$root/data/mounts}"
for dir in "${roots[@]}"; do
  dir="$(echo "$dir" | xargs)"
  [[ -n "$dir" && -d "$dir" ]] || continue
  dir="$(cd "$dir" && pwd)"
  mounts+=(-v "$dir:$dir:ro")
done

# The server hands remote files over on its own loopback address, which the container cannot see.
args=()
for arg in "$@"; do
  args+=("${arg/#http:\/\/127.0.0.1:/http://host.docker.internal:}")
done

exec docker run --rm --pull never --network bridge ${mounts[@]+"${mounts[@]}"} "$image" "${args[@]}"
