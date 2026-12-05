#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Karakara Labs
#
# SPDX-License-Identifier: Apache-2.0

# Shared Podman / Docker runtime resolution and OCI image helpers for shell scripts.
# Mirrors `scripts/containers/runtime.py` (`detect_runtime`): prefers `podman`
# when `CONTAINER_RUNTIME=auto` (default), falling back to `docker`.

detect_container_runtime() {
  local preferred="${CONTAINER_RUNTIME:-auto}"
  case "${preferred}" in
    podman|docker)
      if ! command -v "${preferred}" >/dev/null 2>&1; then
        echo "container-runtime: requested runtime '${preferred}' was not found in PATH" >&2
        return 1
      fi
      CONTAINER_BIN="${preferred}"
      ;;
    auto)
      if command -v podman >/dev/null 2>&1; then
        CONTAINER_BIN="podman"
      elif command -v docker >/dev/null 2>&1; then
        CONTAINER_BIN="docker"
      else
        echo "container-runtime: neither 'podman' nor 'docker' was found in PATH" >&2
        return 1
      fi
      ;;
    *)
      echo "container-runtime: unsupported CONTAINER_RUNTIME='${preferred}' (expected auto, podman, or docker)" >&2
      return 1
      ;;
  esac
  export CONTAINER_BIN
}

container_build_oci() {
  local dockerfile="$1"
  local tag="$2"
  detect_container_runtime
  if [[ "${CONTAINER_BIN}" == "podman" ]]; then
    "${CONTAINER_BIN}" build --format oci -f "${dockerfile}" -t "${tag}" .
  else
    "${CONTAINER_BIN}" build --provenance=false -f "${dockerfile}" -t "${tag}" .
  fi
}
