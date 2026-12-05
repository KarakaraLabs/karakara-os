#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Semiotic AI, Inc.
# SPDX-FileCopyrightText: 2026 Karakara Labs
#
# SPDX-License-Identifier: Apache-2.0

set -euo pipefail

# shellcheck source=lib/dev-env.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/lib/dev-env.sh"
# shellcheck source=lib/container-runtime.sh
source "${SCRIPTS_DIR}/lib/container-runtime.sh"

ACTION="${1:-}"
STACK_DIR="${ROOT_DIR}/operations/observability"

if [[ -z "${ACTION}" ]]; then
  echo "Usage: $0 <up|down|ps|logs>" >&2
  exit 1
fi

detect_container_runtime
cd "${STACK_DIR}" || exit 1

case "${ACTION}" in
  up)
    "${CONTAINER_BIN}" compose up -d
    echo "Grafana:    http://localhost:3000 (admin/admin)"
    echo "Prometheus: http://localhost:9090"
    ;;
  down)
    "${CONTAINER_BIN}" compose down
    ;;
  ps)
    "${CONTAINER_BIN}" compose ps
    ;;
  logs)
    "${CONTAINER_BIN}" compose logs -f --tail=200
    ;;
  *)
    echo "Unknown action: ${ACTION}" >&2
    echo "Usage: $0 <up|down|ps|logs>" >&2
    exit 1
    ;;
esac
