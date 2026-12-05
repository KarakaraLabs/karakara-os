#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Karakara Labs
#
# SPDX-License-Identifier: Apache-2.0

# Build the blessed `node` tool runtime image (P4.9).
# Push it digest-pinned and register the reference with the runner.

set -euo pipefail

# shellcheck source=scripts/lib/dev-env.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/lib/dev-env.sh"

cargo build --release -p baml-tool-supervisor
docker build --provenance=false -f operations/containers/tool-runtime/node.Dockerfile -t karakara/tool-runtime:node-22 .
echo "Image built. Push digest-pinned, then register:"
docker image inspect karakara/tool-runtime:node-22 \
  | awk -F'"' '/"Id":/ { print $4; exit }'
