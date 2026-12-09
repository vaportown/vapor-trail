#!/bin/sh
# Prove pip picks a wheel that starts on each kind of x86-64 Linux system.
# WHEELS holds the x86_64-unknown-linux-gnu and x86_64-unknown-linux-musl wheels of one version.
# On this runner (glibc 2.39 or later) pip must choose the glibc wheel. In a Debian 12 container
# (glibc 2.36) and an Alpine container it must choose the static wheel, and `trail` must run.
# The containers have no network; pip installs only from the local folder.
# Usage: check-wheel-resolution.sh WHEELS VERSION
set -eu
wheels=$(cd "${1:?wheel folder required}" && pwd)
version=${2:?crate version required}
here=$(dirname "$0")

for wheel in "$wheels"/*.whl; do
  echo "$(basename "$wheel"): $(unzip -p "$wheel" "vapor_trail-$version.dist-info/WHEEL" | sed -n 's/^Tag: //p' | tr '\n' ' ')"
done

host=$(mktemp -d)
python3 -m pip download --quiet --disable-pip-version-check --no-index --find-links "$wheels" \
  --only-binary :all: --no-deps --dest "$host" "vapor-trail==$version"
chosen=$(basename "$host"/*.whl)
echo "this runner ($(getconf GNU_LIBC_VERSION)): pip chose $chosen"
case $chosen in *manylinux_2_39_x86_64.whl) ;; *) echo "expected the glibc wheel" >&2; exit 1 ;; esac
rm -rf "$host"

images="
python:3.13-slim-bookworm@sha256:f0fa218d5b06f9b9235024fa061cde2cb141f726de52134471053d2d9b5324a3
python:3.13-alpine3.25@sha256:87f4d9a392eadb3a39dc97fbed5a9cc78656c84b3d9b90661ec819ac16aa44c5
"
for image in $images; do
  reference=$(sh "$here/pull-image.sh" "$image")
  docker run --rm --network none --read-only --tmpfs /tmp:exec --env HOME=/tmp/home \
    --env PIP_DISABLE_PIP_VERSION_CHECK=1 --env TRAIL_VERSION="$version" \
    --volume "$wheels:/wheels:ro" "$reference" /bin/sh -eu -c '
      if [ -e /etc/alpine-release ]; then system="Alpine $(cat /etc/alpine-release)"; else system="$(getconf GNU_LIBC_VERSION)"; fi
      python3 -m pip install --quiet --root-user-action=ignore --no-index --find-links /wheels \
        --only-binary :all: --target /tmp/site "vapor-trail==$TRAIL_VERSION"
      chosen=$(cat /tmp/site/vapor_trail-*.dist-info/WHEEL | sed -n "s/^Tag: //p" | head -1)
      echo "$system: pip installed the wheel tagged $chosen"
      case $chosen in py3-none-musllinux_1_2_x86_64) ;; *) echo "expected the static wheel" >&2; exit 1 ;; esac
      test "$(/tmp/site/bin/trail --version)" = "vapor-trail $TRAIL_VERSION"
      echo "$system: trail --version: vapor-trail $TRAIL_VERSION"
    '
done
