#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Karakara Labs
#
# SPDX-License-Identifier: Apache-2.0

# Fast static hygiene check for `justfile` and `scripts/**/*.sh`:
# 1. Enforces the Issue #43 `justfile` contract: no multi-line `#!/usr/bin/env`
#    shebang recipe bodies, and every referenced `scripts/...` file exists (and
#    is executable when invoked directly via `./scripts/...`).
# 2. Validates `bash -n` syntax across all `scripts/**/*.sh` files.
# 3. Runs `shellcheck -x --severity=warning` (when `shellcheck` is on PATH) on
#    the modularized `justfile` helper scripts and any `.sh` paths passed on
#    the command line (e.g. from `pre-commit`).

set -euo pipefail

ROOT_DIR="${KARAKARA_ROOT_DIR:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)}"
cd "${ROOT_DIR}"

errors=0

fail() {
  echo "SHELL HYGIENE ERROR: $*" >&2
  errors=$((errors + 1))
}

justfile_path="${ROOT_DIR}/justfile"
if [[ ! -f "${justfile_path}" ]]; then
  fail "missing justfile at ${justfile_path}"
else
  # 1a. Forbid inlined shebang recipe bodies in `justfile`.
  while IFS=: read -r lineno line; do
    [[ -z "${lineno:-}" ]] && continue
    fail "justfile:${lineno}: inlined shebang recipe body '${line#"${line%%[![:space:]]*}"}' (move multi-line shell logic to scripts/)"
  done < <(grep -nE '^[[:space:]]+#!/' "${justfile_path}" || true)

  # 1b. Every recipe body must be at most one command line (no multi-line indented blocks).
  prev_indented=0
  lineno=0
  while IFS= read -r line || [[ -n "${line}" ]]; do
    lineno=$((lineno + 1))
    # Skip blank lines and comments inside or outside recipes.
    if [[ "${line}" =~ ^[[:space:]]*$ ]] || [[ "${line}" =~ ^[[:space:]]*# ]]; then
      continue
    fi
    if [[ "${line}" =~ ^[[:space:]]+ ]]; then
      if [[ "${prev_indented}" -eq 1 ]]; then
        fail "justfile:${lineno}: multi-line recipe command (keep justfile recipes single-line; delegate multi-step logic to scripts/)"
      fi
      prev_indented=1
    else
      prev_indented=0
    fi
  done < "${justfile_path}"

  # 1c. Verify every `./scripts/...` or `bash scripts/...` path referenced by a recipe exists.
  lineno=0
  while IFS= read -r line || [[ -n "${line}" ]]; do
    lineno=$((lineno + 1))
    [[ "${line}" =~ ^[[:space:]]+ ]] || continue
    [[ "${line}" =~ ^[[:space:]]*# ]] && continue

    if [[ "${line}" =~ ^[[:space:]]+(\./scripts/[^[:space:]]+) ]]; then
      rel="${BASH_REMATCH[1]#./}"
      target="${ROOT_DIR}/${rel}"
      if [[ ! -f "${target}" ]]; then
        fail "justfile:${lineno}: referenced script '${rel}' does not exist"
      elif [[ ! -x "${target}" ]]; then
        fail "justfile:${lineno}: referenced script '${rel}' is not executable (chmod +x)"
      fi
    elif [[ "${line}" =~ ^[[:space:]]+(bash|uv[[:space:]]+run)[[:space:]]+(scripts/[^[:space:]]+) ]]; then
      rel="${BASH_REMATCH[2]}"
      target="${ROOT_DIR}/${rel}"
      if [[ ! -f "${target}" ]]; then
        fail "justfile:${lineno}: referenced script '${rel}' does not exist"
      fi
    fi
  done < "${justfile_path}"
fi

# 2. `bash -n` syntax validation across all shell scripts under `scripts/`.
if [[ -d "${ROOT_DIR}/scripts" ]]; then
  while IFS= read -r script_file; do
    [[ -z "${script_file}" ]] && continue
    if ! err_out="$(bash -n "${script_file}" 2>&1)"; then
      fail "${script_file#"${ROOT_DIR}/"}: bash -n syntax error: ${err_out}"
    fi
  done < <(find "${ROOT_DIR}/scripts" -type f -name '*.sh' | sort)
fi

# 3. `shellcheck` on modularized scripts + any explicit `.sh` arguments.
if command -v shellcheck >/dev/null 2>&1; then
  sc_targets=()
  for default_target in \
    "scripts/lib/dev-env.sh" \
    "scripts/lib/container-runtime.sh" \
    "scripts/run-agent.sh" \
    "scripts/otel-stack.sh" \
    "scripts/otel-summary.sh" \
    "scripts/check-host.sh" \
    "scripts/tool-runtime-image.sh" \
    "scripts/test-kvm.sh" \
    "scripts/check-shell-hygiene.sh" \
    "scripts/check-doc-links.sh" \
    "scripts/check-doc-claims.sh" \
    "scripts/check-baml-conversation-history.sh"; do
    if [[ -f "${ROOT_DIR}/${default_target}" ]]; then
      sc_targets+=("${ROOT_DIR}/${default_target}")
    fi
  done

  for arg in "$@"; do
    if [[ "${arg}" == *.sh ]] && [[ -f "${arg}" ]]; then
      sc_targets+=("${arg}")
    fi
  done

  if [[ "${#sc_targets[@]}" -gt 0 ]]; then
    if ! shellcheck -x --severity=warning "${sc_targets[@]}"; then
      fail "shellcheck reported warnings/errors"
    fi
  fi
fi

if [[ "${errors}" -gt 0 ]]; then
  echo "Shell & justfile hygiene failed: ${errors} error(s)." >&2
  exit 1
fi

echo "Shell & justfile hygiene passed."
