#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Karakara Labs
#
# SPDX-License-Identifier: Apache-2.0

# Shared development environment bootstrap for scripts invoked from `justfile`
# or standalone. Anchors cwd to the repository root, exports `.env` if present,
# and populates default runner paths/URLs when unset.

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "${ROOT_DIR}"

if [[ -f "${ROOT_DIR}/.env" ]]; then
  set -a
  # shellcheck disable=SC1091
  source "${ROOT_DIR}/.env"
  set +a
fi

PROVENANCE_DB="${PROVENANCE_DB:-provenance.db}"
RUNNER_HTTP_BIND="${RUNNER_HTTP_BIND:-127.0.0.1:18080}"
RUNNER_BASE_URL="${RUNNER_BASE_URL:-http://${RUNNER_HTTP_BIND}}"
REPOSITORY_URL="${REPOSITORY_URL:-${RUNNER_BASE_URL}/repository}"
RUNNER_HTTP_READY_SECS="${RUNNER_HTTP_READY_SECS:-180}"
RUNNER_STATE_DIR="${RUNNER_STATE_DIR:-.runner-state}"
RUNNER_REPOSITORY_DIR="${RUNNER_REPOSITORY_DIR:-.repository}"
KARAK_BIN="${KARAK_BIN:-${CARGO_TARGET_DIR:-target}/release/karak}"

export ROOT_DIR PROVENANCE_DB RUNNER_HTTP_BIND RUNNER_BASE_URL REPOSITORY_URL
export RUNNER_HTTP_READY_SECS RUNNER_STATE_DIR RUNNER_REPOSITORY_DIR KARAK_BIN
