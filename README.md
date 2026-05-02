# yamllint-rust

A Rust implementation of `yamllint`, a linter for YAML files.

This repository is a Rust port of the Python `yamllint` project. It keeps the
same command-line shape and rule behavior where practical, while packaging the
implementation as a native Rust binary.

## Status

The Rust implementation currently passes the upstream rule compatibility suite
used in this repository:

```sh
PYTHONPATH=/tmp/yamllint-pydeps:. python3 tools/rust_rule_compat.py --build
```

At the time of publishing, that compatibility run passes 237 tests.

## Build

```sh
cargo build --release
```

The binary is written to:

```sh
target/release/yamllint
```

## Usage

Lint one or more YAML files:

```sh
cargo run -- path/to/file.yaml
```

Lint from standard input:

```sh
cat file.yaml | cargo run -- -
```

Use inline configuration data:

```sh
cargo run -- -d "extends: default" path/to/file.yaml
```

Use a configuration file:

```sh
cargo run -- -c .yamllint path/to/file.yaml
```

Supported output formats include:

```sh
cargo run -- -f parsable path/to/file.yaml
cargo run -- -f standard path/to/file.yaml
cargo run -- -f github path/to/file.yaml
```

## Verification

Run the Rust test suite:

```sh
cargo test
```

Run clippy with warnings denied:

```sh
cargo clippy -- -D warnings
```

Run the Python compatibility harness against the Rust binary:

```sh
PYTHONPATH=/tmp/yamllint-pydeps:. python3 tools/rust_rule_compat.py --build
```

## Notes

The original Python source tree is still present in this repository because it
is used as the compatibility oracle during the port. The Rust implementation
lives in `src/`, and the compatibility runner lives in `tools/`.

## License

This project follows the upstream license: GPL-3.0-or-later.
