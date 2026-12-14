### Task

<!-- Link the selected task/issue. Private Project drafts may be referenced without copying private discussion. -->

### What changed

<!-- One or two sentences. What did you change AND why? -->

### Type

- [ ] Bug fix
- [ ] New feature
- [ ] Refactor
- [ ] Documentation
- [ ] CI / tooling

### Verification

<!-- State checks actually selected and run, their result, and evidence references. Distinguish failed, skipped, and unverified coverage. Reuse passing evidence unless the change invalidates it. -->

<!-- For affected paths only, include the before/after evidence from docs/en/contributing/testing.md#performance-and-cache-checks.
     Explain any loss of request prefix, cold-miss cost, resource regression or added dependency. -->

<!-- Rust integration: python3 scripts/acceptance/run.py integration
     Focused checks: run.py contract | protocol
     Documentation-only: links, bilingual consistency, git diff --check.
     Live/benchmark: public SDK/CLI command, original verifier, durable facts, resource/cost evidence.
     Include model/settings, selected feature suites, and missing live/platform coverage when relevant.
     No credentials or private request bodies. UI checks apply only to UI changes. -->

Checks and results:

Evidence and limitations:

### Breaking changes

- [ ] No breaking changes
- [ ] Breaking change (describe which callers or stored data are affected and what the current version expects)

<!-- Check that the same change removes superseded code and unused dependencies and updates callers, tests and docs. -->
