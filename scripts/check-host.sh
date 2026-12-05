#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Karakara Labs
#
# SPDX-License-Identifier: Apache-2.0

# Verify the local host has the system deps required to build agents.
# On non-Linux hosts, skips Linux-only checks (libdbus / libcap-ng);
# tsc 6.x is required everywhere.

set -euo pipefail

missing=()
ok=()

if [[ "$(uname)" == "Linux" ]]; then
  if pkg-config --exists dbus-1 2>/dev/null; then
    ok+=("dbus-1:    $(pkg-config --modversion dbus-1)")
  else
    missing+=("libdbus-1-dev (sudo apt install libdbus-1-dev)")
  fi
  if pkg-config --exists libcap-ng 2>/dev/null; then
    ok+=("libcap-ng: $(pkg-config --modversion libcap-ng)")
  else
    missing+=("libcap-ng-dev (sudo apt install libcap-ng-dev)")
  fi
fi

if ! command -v tsc >/dev/null 2>&1; then
  missing+=("typescript@6 (install with: npm install -g typescript@6)")
else
  tsc_version="$(tsc --version 2>/dev/null || true)"
  tsc_major=""
  if [[ "${tsc_version}" =~ ([0-9]+) ]]; then
    tsc_major="${BASH_REMATCH[1]}"
  fi
  if [[ -z "${tsc_major}" || "${tsc_major}" -lt 6 ]]; then
    missing+=("typescript@6 (found '${tsc_version:-unknown}'; install with: npm install -g typescript@6)")
  else
    ok+=("tsc:       ${tsc_version}")
  fi
fi

if [[ "${#missing[@]}" -gt 0 ]]; then
  echo "Missing host deps:" >&2
  for m in "${missing[@]}"; do
    echo "  - ${m}" >&2
  done
  exit 1
fi

echo "Host deps OK:"
printf '  %s\n' "${ok[@]}"
