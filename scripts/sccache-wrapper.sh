#!/bin/sh
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
bin=$(mise -C "$root" which sccache 2>/dev/null || true)
if [ -z "$bin" ]; then
    bin=$(command -v sccache || true)
fi
if [ -n "$bin" ]; then
    exec "$bin" "$@"
fi
exec "$@"
