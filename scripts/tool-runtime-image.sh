#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Karakara Labs
#
# SPDX-License-Identifier: Apache-2.0

# Build the blessed `node` tool runtime image (P4.9) with Podman or Docker.
# Push it digest-pinned and register the reference with the runner.

set -euo pipefail

# shellcheck source=lib/dev-env.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/lib/dev-env.sh"
# shellcheck source=lib/container-runtime.sh
source "${SCRIPTS_DIR}/lib/container-runtime.sh"

cargo build --release -p baml-tool-supervisor
container_build_oci "operations/containers/tool-runtime/node.Dockerfile" "karakara/tool-runtime:node-22"
echo "Image built (${CONTAINER_BIN}). Push digest-pinned, then register:"
"${CONTAINER_BIN}" image inspect karakara/tool-runtime:node-22 --format '{{.Id}}'
