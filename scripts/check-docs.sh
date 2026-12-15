#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Karakara Labs
#
# SPDX-License-Identifier: Apache-2.0

# Run the fast static documentation, Mermaid, BAML transcript, and shell/justfile
# hygiene checks enforced by `.github/workflows/docs-and-hygiene.yml`.

set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "${ROOT_DIR}"

bash scripts/check-doc-links.sh
bash scripts/check-doc-claims.sh
bash scripts/check-baml-conversation-history.sh
bash scripts/check-shell-hygiene.sh
python3 scripts/check-doc-mermaid.py
