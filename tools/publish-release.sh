#!/usr/bin/env bash
# Copyright (c) 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

# Publish validated release assets from the working directory, then verify each digest.
# Usage: publish-release.sh TAG ASSET...
set -euo pipefail
tag=${1:?release tag required}
shift
(($#)) || { echo "release assets required" >&2; exit 1; }
if ! gh release view "$tag" >/dev/null 2>&1; then
  gh release create "$tag" --verify-tag --draft --title "Vapor Trail $tag" --generate-notes
fi
draft=$(gh release view "$tag" --json isDraft --jq .isDraft)
for asset in "$@"; do
  digest=sha256:$(sha256sum "$asset" | cut -d ' ' -f 1)
  current=$(gh release view "$tag" --json assets --jq ".assets[] | select(.name == \"$asset\") | .digest")
  if [[ -z "$current" && "$draft" == true ]]; then
    gh release upload "$tag" "$asset"
    current=$(gh release view "$tag" --json assets --jq ".assets[] | select(.name == \"$asset\") | .digest")
  fi
  [[ "$current" == "$digest" ]] || { echo "Release digest mismatch: $asset" >&2; exit 1; }
done
if [[ "$draft" == true ]]; then
  gh release edit "$tag" --draft=false
fi
