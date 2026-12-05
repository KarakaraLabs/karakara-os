#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Karakara Labs
#
# SPDX-License-Identifier: Apache-2.0

# Run the local Karakara runner and optionally install one or more agents.
#
# Usage:
#   scripts/run-agent.sh [--stdio|--http] [--provenance] [--web|--web-if-present] [<agent-path>...]

set -euo pipefail

# shellcheck source=lib/dev-env.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/lib/dev-env.sh"

usage() {
  cat <<'EOF' >&2
Usage: scripts/run-agent.sh [--stdio|--http] [--provenance] [--web|--web-if-present] [<agent-path>...]

Options:
  --stdio           Run runner with --a2a-stdio (default).
  --http            Run runner in HTTP-only mode (no --a2a-stdio).
  --provenance      Persist provenance to PROVENANCE_DB (default: provenance.db).
  --web             Always pass --web-dir web/dist.
  --web-if-present  Pass --web-dir web/dist only if web/dist exists.
  -h, --help        Show this help message.
EOF
}

mode="stdio"
with_provenance=0
web_mode="none"
agents=()

while [[ $# -gt 0 ]]; do
  case "$1" in
    --stdio)
      mode="stdio"
      shift
      ;;
    --http)
      mode="http"
      shift
      ;;
    --provenance)
      with_provenance=1
      shift
      ;;
    --web)
      web_mode="always"
      shift
      ;;
    --web-if-present)
      web_mode="if-present"
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    --)
      shift
      agents+=("$@")
      break
      ;;
    -*)
      echo "run-agent.sh: unknown option: $1" >&2
      usage
      exit 2
      ;;
    *)
      agents+=("$1")
      shift
      ;;
  esac
done

serve_args=(
  serve
  --serve-http "${RUNNER_HTTP_BIND}"
  --repository-url "${REPOSITORY_URL}"
  --state-dir "${RUNNER_STATE_DIR}"
  --repository-dir "${RUNNER_REPOSITORY_DIR}"
)

if [[ "${with_provenance}" -eq 1 ]]; then
  serve_args+=(--provenance-db "${PROVENANCE_DB}")
fi

if [[ "${mode}" == "stdio" ]]; then
  serve_args+=(--a2a-stdio)
fi

if [[ "${web_mode}" == "always" ]] || { [[ "${web_mode}" == "if-present" ]] && [[ -d web/dist ]]; }; then
  serve_args+=(--web-dir web/dist)
fi

install_agents() {
  local wait_bin="${WAIT_RUNNER_HTTP_BIN:-${SCRIPTS_DIR}/wait-runner-http.sh}"
  "${wait_bin}" "${RUNNER_BASE_URL}" "${RUNNER_HTTP_READY_SECS}"
  local agent
  for agent in "${agents[@]}"; do
    "${KARAK_BIN}" install agent \
      --path "${agent}" \
      --repository-url "${REPOSITORY_URL}" \
      --url "${RUNNER_BASE_URL}"
  done
}

if [[ "${mode}" == "stdio" ]]; then
  if [[ ${#agents[@]} -gt 0 ]]; then
    install_agents &
  fi
  exec "${KARAK_BIN}" "${serve_args[@]}"
else
  "${KARAK_BIN}" "${serve_args[@]}" &
  runner_pid=$!
  trap 'kill "${runner_pid}" 2>/dev/null || true' EXIT
  if [[ ${#agents[@]} -gt 0 ]]; then
    install_agents
  fi
  wait "${runner_pid}"
fi
