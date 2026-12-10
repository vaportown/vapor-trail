#!/bin/sh
# Copyright (c) 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

# Run a static Linux `trail` binary inside containers of an old glibc distribution and of Alpine.
# Each image is pinned by the digest of its multi-architecture index, so the runner pulls the
# image for its own architecture. Containers run without a network and with a read-only binary.
# Usage: smoke-linux-containers.sh BINARY VERSION
set -eu
binary=${1:?binary required}
version=${2:?crate version required}
directory=$(cd "$(dirname "$binary")" && pwd)
name=$(basename "$binary")

# Ubuntu 22.04 (glibc 2.35) is the oldest Ubuntu LTS in standard support, and Debian 12 has glibc 2.36.
# Both are older than the glibc 2.39 the x86_64-unknown-linux-gnu binary needs. Alpine uses musl.
images="
ubuntu:22.04@sha256:b000e69a50ff940390233025e7a337fb8469b509e2334fa4d018ac30f3e18cdb
debian:12-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e
alpine:3.25@sha256:69447917796609cfd4bc55d0e4989e311549510ca3c5ee4eb768e25dce5f78bc
"

for image in $images; do
  reference=$(sh "$(dirname "$0")/pull-image.sh" "$image")
  echo "== $image"
  docker run --rm --network none --read-only --tmpfs /tmp \
    --env HOME=/tmp/home --env TRAIL_VERSION="$version" \
    --volume "$directory:/opt/trail:ro" "$reference" /bin/sh -eu -c '
      trail=/opt/trail/'"$name"'
      if [ -e /etc/alpine-release ]; then
        echo "C library: musl, Alpine $(cat /etc/alpine-release)"
      else
        echo "C library: $(getconf GNU_LIBC_VERSION)"
      fi
      test "$("$trail" --version)" = "vapor-trail $TRAIL_VERSION"
      echo "trail --version: vapor-trail $TRAIL_VERSION"
      mkdir -p /tmp/home /tmp/claude/project
      printf "%s\n" \
        "{\"type\":\"user\",\"timestamp\":\"2026-12-01T10:00:00Z\",\"uuid\":\"u1\",\"sessionId\":\"smoke\",\"message\":{\"role\":\"user\",\"content\":\"fix the bug\"}}" \
        "{\"type\":\"assistant\",\"timestamp\":\"2026-12-01T10:00:05Z\",\"uuid\":\"u2\",\"sessionId\":\"smoke\",\"requestId\":\"q1\",\"message\":{\"id\":\"r1\",\"model\":\"claude-opus-5-5\",\"stop_reason\":\"end_turn\",\"usage\":{\"input_tokens\":1000,\"cache_creation_input_tokens\":0,\"cache_read_input_tokens\":20000,\"output_tokens\":300},\"content\":[{\"type\":\"text\",\"text\":\"done\"}]}}" \
        > /tmp/claude/project/smoke.jsonl
      synced=$("$trail" --db /tmp/trail.sqlite3 sync --claude /tmp/claude)
      echo "trail sync: $synced"
      case $synced in *"\"indexed\": 1,"*) ;; *) echo "sync did not index the transcript" >&2; exit 1 ;; esac
      "$trail" --db /tmp/trail.sqlite3 list --limit 5 | grep -Fq "\"model\": \"claude-opus-5-5\""
      "$trail" --db /tmp/trail.sqlite3 status | grep -q "^Vapor Trail "
      echo "trail list and trail status: ok"
    '
done
