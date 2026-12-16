#!/bin/sh
# Copyright (c) 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

# Exercise fallback without using Docker or waiting on a registry.
set -eu
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
image=ubuntu:22.04@sha256:b000e69a50ff940390233025e7a337fb8469b509e2334fa4d018ac30f3e18cdb
mirror=public.ecr.aws/docker/library/ubuntu@${image#*@}
cat > "$tmp/docker" <<'DOCKER'
#!/bin/sh
[ "$1" = pull ] && [ "$2" = --quiet ] && [ "$3" = "$available" ]
DOCKER
cat > "$tmp/sleep" <<'SLEEP'
#!/bin/sh
echo "$1" >> "$log"
SLEEP
chmod +x "$tmp/docker" "$tmp/sleep"
pull() {
  PATH="$tmp" available="$1" log="$tmp/delays" /bin/sh tools/pull-image.sh "$2"
}

test "$(pull "$image" "$image")" = "$image"
test "$(pull "$mirror" "$image")" = "$mirror"
test ! -e "$tmp/delays"
if pull ubuntu:latest ubuntu:latest || pull none "$image"; then
  echo "accepted an unpinned or unavailable image" >&2
  exit 1
fi
test "$(awk '{ sum += $1 } END { print sum }' "$tmp/delays")" -le 6
