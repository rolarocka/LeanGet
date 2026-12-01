#!/usr/bin/env bash
# Cloudflare Pages build for the LeanGet website.
#   Build command:          bash site/build.sh
#   Build output directory: site
#   Root directory:         (repository root)
# Copies the screenshots and the icon next to the page so they live in the repository only once.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p site/assets
cp docs/screenshots/*.png site/assets/
cp extension/icons/icon-128.png site/assets/
echo "site/assets ready: $(ls site/assets | wc -l) files"
