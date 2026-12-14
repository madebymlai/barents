# Contributing

Thanks for taking an interest in Barents. Bug reports, fixes, test coverage, venue adapter improvements, and clearer documentation are all welcome.

If you have a larger change in mind or want to add a new capability, open an issue first. Talking through the approach before writing code usually saves everyone time.

## Before you start

One principle shapes most decisions in this repository: Barents builds directly on [NautilusTrader](https://github.com/nautechsystems/nautilus_trader) and uses its plain APIs rather than wrapping them. Before proposing a new abstraction or custom path, check whether Nautilus already provides what you need at the pinned commit in [Cargo.toml](Cargo.toml). When Nautilus lacks something Barents needs, we track the gap with an [upstream tracking issue](.github/ISSUE_TEMPLATE/upstream_tracking.md) so any temporary code can be removed once Nautilus adds support (see [Architecture](docs/architecture.md)).

## Ways to help

- **Report bugs**: If Barents behaves differently from its docs or `--help`, open a [bug report](.github/ISSUE_TEMPLATE/bug_report.md) with the config, command, and error or unexpected behavior.
- **Suggest improvements**: Open an [enhancement request](.github/ISSUE_TEMPLATE/feature_request.md) describing what you are trying to run and where the current design falls short.
- **Improve docs and examples**: Fixing a confusing explanation, stale reference, or unclear error message is always appreciated.
- **Send pull requests**: Pick up an open issue or open one for your idea, then open a pull request against `develop`.

## Working on a change

### Setup

Install the build tools listed in [README prerequisites](README.md#prerequisites), fork or clone the repository, and branch from `develop`:

```sh
git checkout develop
git checkout -b my-change
```

`develop` is the integration branch; `main` tracks releases.

If you have `prek` installed, enable the local hooks so formatting, lints, markdown checks, and commit-message rules run automatically:

```sh
prek install
```

### Local checks

Before opening a pull request, run the test suite, Clippy, and the pre-commit hooks against `develop`:

```sh
cargo test
cargo clippy --all-targets --all-features -- -D warnings
CHANGED_BASE_SHA=$(git merge-base origin/develop HEAD) prek run --all-files
```

- If you change a strategy folder (`src/strategy/examples/<name>/`), also run its strategy-gated unit tests: `cargo test --features strategy-tests --lib strategy::<name>::`.
- Real-venue tests under `tests/live/` are opt-in and gated by environment variables because they talk to broker or data accounts and can place orders or rotate tokens. Read the target venue guide and [Testing](docs/testing.md#live-tests) before running them.

## Pull requests

- Keep each pull request focused on a single change and target `develop`.
- Fill out the [pull request template](.github/pull_request_template.md).
- Write commit subjects and PR titles in capitalized imperative style, 60 characters or fewer, without Conventional Commits prefixes (`feat:`, `fix:`). For example: `Align Databento definition windows to UTC midnight`.
- Cover new or changed behavior with tests at the right layer (see [Testing](docs/testing.md)).
- Update the owning module's README when workflows or constraints change, and add a short one-line entry to the top section of [RELEASES.md](RELEASES.md) (see [Releases](docs/releases.md)).

## Guides and conventions

Each topic has one authoritative guide:

- [Architecture](docs/architecture.md): Design rules, workspace layout, and process constraints.
- [Testing](docs/testing.md): Test layers, fixtures, and live test isolation.
- [Documentation](docs/documentation.md): README style, code comments, doc comments, and Rustdoc rules.
- [Releases](docs/releases.md): Release notes format and publishing workflow.

## License

By contributing to Barents, you agree that your contributions will be licensed under the [Apache-2.0](LICENSE) license.
