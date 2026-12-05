#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Karakara Labs
#
# SPDX-License-Identifier: Apache-2.0

# Real-VM lane for the v2 Sandbox tier: supervisor isolation matrix + tool VM
# lifecycle (owner label, teardown removes, restart sweep). Needs /dev/kvm,
# podman or docker, and the local registry at localhost:5001.

set -euo pipefail

# shellcheck source=lib/dev-env.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/lib/dev-env.sh"
# shellcheck source=lib/container-runtime.sh
source "${SCRIPTS_DIR}/lib/container-runtime.sh"

[[ -e /dev/kvm ]] || { echo "test-kvm: /dev/kvm is not available" >&2; exit 1; }

if [[ -z "${KARAKARA_KVM_IMAGE:-}" ]]; then
  ref="localhost:5001/karakara/tool-runtime:node-22"
  container_build_oci "operations/containers/tool-runtime/node.Dockerfile" "${ref}"
  "${CONTAINER_BIN}" push "${ref}" >/dev/null
  KARAKARA_KVM_IMAGE="$("${CONTAINER_BIN}" image inspect "${ref}" \
    --format '{{range .RepoDigests}}{{println .}}{{end}}' \
    | grep '^localhost:5001/karakara/tool-runtime@sha256:' | head -1)"
  export KARAKARA_KVM_IMAGE
fi

[[ "${KARAKARA_KVM_IMAGE}" == *@sha256:* ]] || { echo "test-kvm: KARAKARA_KVM_IMAGE must be digest-pinned" >&2; exit 1; }
echo "test-kvm: image ${KARAKARA_KVM_IMAGE}"
cargo nextest run -p baml-rt-tools --features sandbox-e2e-kvm \
  --test external_tools_supervisor_kvm --no-fail-fast
