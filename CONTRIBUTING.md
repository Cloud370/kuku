# Contributing to kuku

[中文](CONTRIBUTING.zh.md)

The following contributions are welcome:

- Bug fixes
- New LLM Provider support
- Windows, macOS, or Linux platform-specific fixes
- Missing standard behavior
- Documentation improvements
- Test coverage

For new features, larger refactors, or API changes, open an Issue first to align on the approach with maintainers before writing code.

Chinese is preferred for Issues and PRs; English is equally welcome. Follow [Conventional Commits](docs/en/contributing/development.md#git-and-platform-rules) for commit messages.

## Code style

Follow [Code style](docs/en/contributing/code-style.md) and format changed Rust files once after editing stops.

## Development

```bash
# Build
cargo build

# Run workspace contract tests
python3 scripts/acceptance/run.py contract

# Run CLI
cargo run -- run say hello
```

## Pull requests

- **Every PR must link an Issue.** Open one first if none exists; unlinked PRs are closed directly.
- Keep PRs focused—one logically complete change per PR.
- Complete required verification per [Testing](docs/en/contributing/testing.md) before pushing.
- Fill out the PR template completely.

PRs that ignore these guidelines may be closed directly.
