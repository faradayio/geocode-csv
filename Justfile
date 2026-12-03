# This is a `justfile`, which is sort of like a less crufty makefile
# It's processed using <https://github.com/casey/just>, which you can
# install using `cargo install -f just`
#
# To see a list of available commands, run `just --list`

# Look up our version using cargo.
VERSION := `cargo metadata --format-version 1 | jq -r '.packages[] | select(.name == "geocode-csv") | .version'`

# Print the current version.
version:
    @echo "{{VERSION}}"

# Our CLI tests use `cli_test_dir`, which looks for the `geocode-csv` binary
# next to the test executable and falls back to PATH. Cargo 1.100 moved test
# executables out of `target/debug/deps`, so only the fallback finds it.
TEST_PATH := justfile_directory() + "/target/debug:" + env_var("PATH")

# Check to make sure that we're in releasable shape.
check:
  cargo fmt -- --check
  cargo deny check
  cargo clippy -- -D warnings
  PATH="{{TEST_PATH}}" cargo test --all

# Check to make sure our working copy is clean.
check-clean:
    git diff-index --quiet HEAD --

# Test against real network services, including Smarty.
test-full:
  PATH="{{TEST_PATH}}" cargo test --all -- --include-ignored

# Release via crates.io and GitHub.
release: check check-clean
  cargo publish
  git tag v{{VERSION}}
  git push
  git push --tags