## Summary

<!-- What does this change do, and what problem does it solve? Link the issue
it resolves with a closing keyword, e.g. `Closes #123`. -->

## What's in the diff

<!-- A bullet per file or logical unit. Call out anything a reviewer should
look at first. -->

## Commands run

<!-- How you verified the change locally before opening the PR. -->

- [ ] `just fmt` / `cargo fmt --check` clean
- [ ] `just clippy` (`cargo clippy --workspace --all-targets --all-features -- -D warnings`) clean
- [ ] `just test-crate <crate>` / `just test-unit` pass for affected crates
- [ ] `bash scripts/check-doc-links.sh`, `bash scripts/check-doc-claims.sh`, and `python3 scripts/check-doc-mermaid.py` pass (when touching docs or Markdown)
- [ ] `just regen-fixtures` run with no uncommitted drift (when touching BAML or agent schemas)
- [ ] `reuse lint` clean (SPDX headers / `REUSE.toml` coverage)

## Checklist

- [ ] Commit subjects and the PR title use scoped [Conventional Commits](https://www.conventionalcommits.org/) (`<type>(<scope>): <imperative summary>`)
- [ ] Linked to a GitHub Issue (`Closes #<NUMBER>`)
- [ ] Documentation updated where behavior changed
- [ ] No secrets, credentials, or internal-only scratch paths in the diff
