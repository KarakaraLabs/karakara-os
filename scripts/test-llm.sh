#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Karakara Labs
#
# SPDX-License-Identifier: Apache-2.0

# Run only the tests that call a model: the ones the `llm-tests` features add to
# the workspace, plus the ones named in ALWAYS_BUILT below. The set is computed
# from the two feature sets, so a new LLM test is picked up without editing this
# file. Needs `cargo-nextest` and `OPENROUTER_API_KEY`.
#
# Usage: test-llm.sh <features-with-llm> <features-without-llm>

set -euo pipefail

# shellcheck source=lib/dev-env.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/lib/dev-env.sh"

[[ $# -eq 2 ]] || { echo "usage: test-llm.sh <features-with-llm> <features-without-llm>" >&2; exit 2; }
with_llm="$1"
without_llm="$2"

# LLM tests compiled under every feature set; they skip themselves without a key.
# `just test` excludes the same names.
ALWAYS_BUILT=(test_e2e_llm_interceptor_with_baml_execution)

list_tests() {
  cargo nextest list --workspace --locked --features "$1" -T oneline 2>/dev/null | LC_ALL=C sort -u
}

filter=""
add() { filter="${filter:+${filter} | }$1"; }

# Lines are `<binary-id> <test-name>`.
while read -r binary test; do
  [[ -n "${binary}" ]] && add "(binary_id(=${binary}) & test(=${test}))"
done < <(LC_ALL=C comm -23 <(list_tests "${with_llm}") <(list_tests "${without_llm}"))
for test in "${ALWAYS_BUILT[@]}"; do
  add "test(=${test})"
done

export OTEL_SDK_DISABLED=true OTEL_TRACES_EXPORTER=none OTEL_METRICS_EXPORTER=none \
  OTEL_LOGS_EXPORTER=none OTEL_EXPORTER_OTLP_ENDPOINT=""
cargo nextest run --workspace --locked --profile ci-merged --no-fail-fast \
  --features "${with_llm}" -E "${filter}"
