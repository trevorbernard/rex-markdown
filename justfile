# List the available recipes
default:
  @just --list --justfile {{justfile()}}

build:
    cargo build

build-release:
    cargo build --release

run *args:
    cargo run --release -- {{args}}

test:
    cargo nextest run

fmt:
    cargo fmt

lint:
    cargo clippy --all-targets -- -D warnings

# Render a file to PNG, for checking output without a terminal
png file out="out.png":
    cargo run --release -- --png {{out}} {{file}}

dev: fmt lint test

package:
    nix build

check: dev package

clean:
    cargo clean
    @rm -f result result-*
