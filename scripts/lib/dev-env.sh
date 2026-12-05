#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Karakara Labs
#
# SPDX-License-Identifier: Apache-2.0

# Shared development environment bootstrap for scripts invoked from `justfile`
# or standalone. Anchors cwd to the repository root, loads `.env` defaults
# without clobbering explicit caller environment overrides, and populates
# default runner paths/URLs.

SCRIPTS_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ROOT_DIR="${KARAKARA_ROOT_DIR:-$(cd "${SCRIPTS_DIR}/.." && pwd)}"
cd "${ROOT_DIR}" || exit 1

# Preserve explicit caller overrides across `.env` sourcing (matching `just`'s
# `set dotenv-load` precedence where caller env wins over `.env`).
_caller_provenance_db="${PROVENANCE_DB-}"
_has_provenance_db="${PROVENANCE_DB+1}"
_caller_http_bind="${RUNNER_HTTP_BIND-}"
_has_http_bind="${RUNNER_HTTP_BIND+1}"
_caller_base_url="${RUNNER_BASE_URL-}"
_has_base_url="${RUNNER_BASE_URL+1}"
_caller_repo_url="${REPOSITORY_URL-}"
_has_repo_url="${REPOSITORY_URL+1}"
_caller_ready_secs="${RUNNER_HTTP_READY_SECS-}"
_has_ready_secs="${RUNNER_HTTP_READY_SECS+1}"
_caller_state_dir="${RUNNER_STATE_DIR-}"
_has_state_dir="${RUNNER_STATE_DIR+1}"
_caller_repo_dir="${RUNNER_REPOSITORY_DIR-}"
_has_repo_dir="${RUNNER_REPOSITORY_DIR+1}"
_caller_karak_bin="${KARAK_BIN-}"
_has_karak_bin="${KARAK_BIN+1}"

if [[ -f "${ROOT_DIR}/.env" ]]; then
  set -a
  # shellcheck disable=SC1091
  source "${ROOT_DIR}/.env"
  set +a
fi

[[ -n "${_has_provenance_db}" ]] && PROVENANCE_DB="${_caller_provenance_db}"
[[ -n "${_has_http_bind}" ]] && RUNNER_HTTP_BIND="${_caller_http_bind}"
[[ -n "${_has_base_url}" ]] && RUNNER_BASE_URL="${_caller_base_url}"
[[ -n "${_has_repo_url}" ]] && REPOSITORY_URL="${_caller_repo_url}"
[[ -n "${_has_ready_secs}" ]] && RUNNER_HTTP_READY_SECS="${_caller_ready_secs}"
[[ -n "${_has_state_dir}" ]] && RUNNER_STATE_DIR="${_caller_state_dir}"
[[ -n "${_has_repo_dir}" ]] && RUNNER_REPOSITORY_DIR="${_caller_repo_dir}"
[[ -n "${_has_karak_bin}" ]] && KARAK_BIN="${_caller_karak_bin}"

unset _caller_provenance_db _has_provenance_db _caller_http_bind _has_http_bind
unset _caller_base_url _has_base_url _caller_repo_url _has_repo_url
unset _caller_ready_secs _has_ready_secs _caller_state_dir _has_state_dir
unset _caller_repo_dir _has_repo_dir _caller_karak_bin _has_karak_bin

PROVENANCE_DB="${PROVENANCE_DB:-provenance.db}"
RUNNER_HTTP_BIND="${RUNNER_HTTP_BIND:-127.0.0.1:18080}"
RUNNER_BASE_URL="${RUNNER_BASE_URL:-http://${RUNNER_HTTP_BIND}}"
REPOSITORY_URL="${REPOSITORY_URL:-${RUNNER_BASE_URL}/repository}"
RUNNER_HTTP_READY_SECS="${RUNNER_HTTP_READY_SECS:-180}"
RUNNER_STATE_DIR="${RUNNER_STATE_DIR:-.runner-state}"
RUNNER_REPOSITORY_DIR="${RUNNER_REPOSITORY_DIR:-.repository}"
KARAK_BIN="${KARAK_BIN:-${CARGO_TARGET_DIR:-target}/release/karak}"

export SCRIPTS_DIR ROOT_DIR PROVENANCE_DB RUNNER_HTTP_BIND RUNNER_BASE_URL
export REPOSITORY_URL RUNNER_HTTP_READY_SECS RUNNER_STATE_DIR
export RUNNER_REPOSITORY_DIR KARAK_BIN
