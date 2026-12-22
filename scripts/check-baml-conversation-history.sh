#!/usr/bin/env bash

# SPDX-FileCopyrightText: 2026 Semiotic AI, Inc.
#
# SPDX-License-Identifier: Apache-2.0

# Reject BAML that references v0 `ctx.tags` or legacy `conversation_history` —
# canonical history in BAML v1 is the host-injected `conversation_transcript: string?`
# parameter only (see docs/assertions/intent-based-planning-and-session-prompting.md).
#
# Usage: from repo root. No args: scan agents/, examples/agents/, tests/fixtures/agents/,
# and baml_src/ .baml files. Or pass .baml paths (pre-commit).
set -euo pipefail

root=$(git rev-parse --show-toplevel 2>/dev/null || true)
if [[ -z "$root" ]]; then
  root="."
fi
cd "$root"

if ! command -v rg &>/dev/null; then
  echo >&2 "check-baml-conversation-history: ripgrep (rg) is required"
  exit 1
fi

baml_files=()
if [[ $# -gt 0 ]]; then
  for a; do
    case "$a" in
    *.baml) baml_files+=("$a") ;;
    esac
  done
else
  while IFS= read -r p; do
    baml_files+=("$p")
  done < <(find agents examples/agents tests/fixtures/agents baml_src -name '*.baml' -type f 2>/dev/null | sort)
fi

if [[ ${#baml_files[@]} -eq 0 ]]; then
  exit 0
fi

bad=0
for f in "${baml_files[@]}"; do
  [[ -f "$f" ]] || continue
  if rg -n "ctx\.tags" "$f" >/dev/null 2>&1; then
    echo >&2 "$f: forbidden v0 ctx.tags reference — declare conversation_transcript: string? or tool_schema_prelude: string? instead"
    bad=1
  fi
  if rg -n "\bconversation_history\s*:|\$\{[^}]*\bconversation_history\b" "$f" >/dev/null 2>&1; then
    echo >&2 "$f: forbidden conversation_history reference — use conversation_transcript: string? only"
    bad=1
  fi
done

exit "$bad"
