.DEFAULT_GOAL := help

BASE_REF ?= origin/develop

.PHONY: help build test clippy fmt doc pre-commit install-hooks

help: ## Show available targets
	@awk 'BEGIN {FS = ":.*## "} /^[a-zA-Z0-9_-]+:.*## / {printf "  %-16s %s\n", $$1, $$2}' $(MAKEFILE_LIST)

build: ## Build the release binary
	cargo build --release

test: ## Run workspace unit and integration tests
	cargo test

clippy: ## Run Clippy across all targets and features with warnings denied
	cargo clippy --workspace --all-targets --all-features -- -D warnings

fmt: ## Format Rust sources using nightly rustfmt
	cargo +nightly fmt

doc: ## Build workspace Rustdoc with warnings denied
	RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps

pre-commit: ## Run all pre-commit hooks against BASE_REF (default: origin/develop)
	CHANGED_BASE_SHA=$$(git merge-base $(BASE_REF) HEAD) prek run --all-files

install-hooks: ## Install local git pre-commit and commit-msg hooks
	prek install
