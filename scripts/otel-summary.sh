#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Karakara Labs
#
# SPDX-License-Identifier: Apache-2.0

# Print a text summary of top latency consumers from Prometheus metrics.
#
# Usage:
#   scripts/otel-summary.sh [window]
# Example:
#   scripts/otel-summary.sh 15m

set -euo pipefail

PROM_URL="${PROM_URL:-http://localhost:9090}"
W="${1:-30m}"

q() {
  local expr="$1"
  curl -sG "${PROM_URL}/api/v1/query" --data-urlencode "query=${expr}"
}

# Growth of counter/histogram series over the window. increase() misses
# series born inside the window (each runner process starts fresh ones),
# so a short run whose first export already holds its final value reads
# as 0. Instead: end value minus the value a window ago, and the full end
# value for series that did not exist then. One series is one process, so
# there are no counter resets to correct for.
inc() {
  echo "((last_over_time($1[${W}]) - ($1 offset ${W})) or last_over_time($1[${W}]))"
}

fmt_ms() {
  local v="${1:-0}"
  awk -v v="${v}" 'BEGIN {
    if (v == "" || v == "null" || v == "NaN") { print "n/a"; exit }
    if (v >= 1000) { printf "%.2fs", v/1000.0; exit }
    printf "%.0fms", v
  }'
}

fmt_n() {
  local v="${1:-0}"
  awk -v v="${v}" 'BEGIN {
    if (v == "" || v == "null" || v == "NaN") { print "n/a"; exit }
    printf "%.0f", v
  }'
}

echo "== OTEL summary (window: ${W}) =="
echo "   Totals cover every process run in the window. Averages that follow blend"
echo "   them, so an old slow run inflates the mean. The provenance table below is"
echo "   per run for that reason."
echo

echo "-- Total time split --"
llm_total="$(q "sum($(inc baml_rt_llm_call_duration_ms_sum))" | jq -r '.data.result[0].value[1] // "0"')"
tool_total="$(q "sum($(inc baml_rt_tool_invocation_duration_ms_sum))" | jq -r '.data.result[0].value[1] // "0"')"
echo "LLM total:  $(fmt_ms "${llm_total}")"
echo "Tool total: $(fmt_ms "${tool_total}")"
echo

echo "-- Provenance read stages, mean per call, per process run --"
# last_over_time rather than increase: a finished run keeps its final cumulative
# value, so the ratio is that run's mean per call. increase() needs two or more
# samples, which drops short runs to zero and makes a slow old run look free.
stage_means="$(q "sum by (service_instance_id, stage) (last_over_time(baml_rt_quickjs_context_projection_stage_duration_ms_sum[${W}])) / sum by (service_instance_id, stage) (last_over_time(baml_rt_quickjs_context_projection_stage_duration_ms_count[${W}]))")"
live_ids="$(q "max by (service_instance_id) (count_over_time(baml_rt_quickjs_context_projection_stage_duration_ms_count[3m]))" \
  | jq -r '[.data.result[]?.metric.service_instance_id // empty] | join(" ")')"
if [[ "$(echo "${stage_means}" | jq -r '.data.result | length')" == "0" ]]; then
  echo "  (no projection stage samples in this window)"
else
  # One row per stage per run. Runs are never averaged together.
  echo "${stage_means}" \
    | jq -r '.data.result[]? | "\(.metric.service_instance_id // "?")\t\(.metric.stage // "?")\t\(.value[1])"' \
    | sort -t$'\t' -k1,1 -k2,2 \
    | awk -F'\t' -v live="${live_ids}" '
        BEGIN { n = split(live, a, " "); for (i = 1; i <= n; i++) if (a[i] != "") alive[a[i]] = 1 }
        $3 + 0 < 0.5 { next }
        {
          mark = ($1 in alive) ? "*" : " "
          printf "  %s %-8s %-22s %9.1f ms\n", mark, substr($1, 1, 8), $2, $3
        }'
  echo "  (* = process still running; unmarked rows are finished runs)"
  echo "  (stages under 1 ms are omitted)"
fi
echo

echo "-- LLM total time by function (desc) --"
while IFS=$'\t' read -r fn v; do
  [[ -z "${fn:-}" ]] && continue
  printf "%-45s %10s\n" "${fn}" "$(fmt_ms "${v}")"
done < <(
  q "sort_desc(sum by (function) ($(inc baml_rt_llm_call_duration_ms_sum)))" \
    | jq -r '.data.result[]? | "\(.metric.function // "unknown")\t\(.value[1])"'
)
echo

echo "-- LLM average latency by function --"
while IFS=$'\t' read -r fn v; do
  [[ -z "${fn:-}" ]] && continue
  printf "%-45s %10s\n" "${fn}" "$(fmt_ms "${v}")"
done < <(
  q "(sum by (function) ($(inc baml_rt_llm_call_duration_ms_sum)) / sum by (function) ($(inc baml_rt_llm_call_duration_ms_count))) and on (function) (sum by (function) ($(inc baml_rt_llm_call_duration_ms_count)) > 0)" \
    | jq -r '.data.result[]? | "\(.metric.function // "unknown")\t\(.value[1])"'
)
echo

echo "-- Tool total time by tool (desc) --"
while IFS=$'\t' read -r tool v; do
  [[ -z "${tool:-}" ]] && continue
  printf "%-45s %10s\n" "${tool}" "$(fmt_ms "${v}")"
done < <(
  q "sort_desc(sum by (tool) ($(inc baml_rt_tool_invocation_duration_ms_sum)))" \
    | jq -r '.data.result[]? | "\(.metric.tool // "unknown")\t\(.value[1])"'
)
echo

echo "-- Tool calls by tool --"
while IFS=$'\t' read -r tool v; do
  [[ -z "${tool:-}" ]] && continue
  printf "%-45s %10s\n" "${tool}" "$(fmt_n "${v}")"
done < <(
  q "sum by (tool) ($(inc baml_rt_tool_invocation_total))" \
    | jq -r '.data.result[]? | "\(.metric.tool // "unknown")\t\(.value[1])"'
)
echo

# v2 Sandbox tier (baml_rt_tools meter). Gauges are summed over the
# processes still exporting; events and denials grow over the window.
# rows <prefix> <comma-separated labels> <expr>: one line per result,
# named by its label values; "(none)" when the query is empty.
rows() {
  local prefix="$1" labels="$2" expr="$3" any=0
  while IFS=$'\t' read -r name v; do
    [[ -z "${name:-}" ]] && continue
    any=1
    printf "%-45s %10s\n" "${prefix}${name}" "$(fmt_n "${v}")"
  done < <(q "${expr}" | jq -r --arg l "${labels}" '.data.result[]? | "\(.metric | to_entries | map(select(.key | IN($l | split(",")[]))) | map(.value) | join("/"))\t\(.value[1])"')
  [[ "${any}" == "1" ]] || echo "  (none)"
}

echo "-- Tool VMs --"
rows "active " trust_domain "sum by (trust_domain) (baml_rt_tools_tool_vm_active)"
inflight="$(q "sum(baml_rt_tools_tool_vm_calls_inflight)" | jq -r '.data.result[0].value[1] // "0"')"
printf "%-45s %10s\n" "calls in flight" "$(fmt_n "${inflight}")"
rows "" event,reason "sum by (event, reason) ($(inc baml_rt_tools_tool_vm_lifecycle_total)) > 0"
boot="$(q "sum($(inc baml_rt_tools_tool_vm_boot_duration_ms_sum)) / sum($(inc baml_rt_tools_tool_vm_boot_duration_ms_count))" | jq -r '.data.result[0].value[1] // "NaN"')"
printf "%-45s %10s\n" "mean boot" "$(fmt_ms "${boot}")"
cpu="$(q "sum($(inc baml_rt_tools_tool_call_cpu_ms_sum)) / sum($(inc baml_rt_tools_tool_call_cpu_ms_count))" | jq -r '.data.result[0].value[1] // "NaN"')"
printf "%-45s %10s\n" "mean guest cpu per call" "$(fmt_ms "${cpu}")"
rss="$(q "sum($(inc baml_rt_tools_tool_call_peak_rss_kib_sum)) / sum($(inc baml_rt_tools_tool_call_peak_rss_kib_count))" | jq -r '.data.result[0].value[1] // "NaN"')"
printf "%-45s %10s\n" "mean guest peak rss (KiB)" "$(fmt_n "${rss}")"
echo
echo "-- Tool grant denials by reason --"
rows "" reason "sum by (reason) ($(inc baml_rt_tools_tool_grant_denied_total)) > 0"
