# Contributing to MeshX

Thanks for helping out. You can contribute by reporting bugs, suggesting
features, improving the docs or sending code.

MeshX is early and changes quickly, so for anything bigger than a small fix,
open an issue first to agree on the approach before you write the code.

## Reporting bugs and requesting features

Open an issue at <https://github.com/meshx-org/meshx/issues>.

For a bug, include:

- the output of `meshx --version` and your operating system,
- the output of `meshx doctor`,
- the steps to reproduce it, what you expected, and what happened instead.

For a feature request, describe the problem you want solved, not only the
solution you have in mind.

**Security issues:** don't open a public issue. Follow [SECURITY.md](SECURITY.md)
to report them privately.

## Setting up

You need:

- [Rust](https://www.rust-lang.org/tools/install). `rust-toolchain.toml` pins
  the stable channel, so `rustup` installs the right version the first time you
  run `cargo`.
- The nightly toolchain, for formatting only: `rustup toolchain install nightly --component rustfmt`.

CI also installs these before it builds and tests; install them to match it:

- [protoc](https://grpc.io/docs/protoc-installation/) 29 or later
- [wasm-tools](https://github.com/bytecodealliance/wasm-tools)
- [Go](https://go.dev/dl/) and [TinyGo](https://tinygo.org/getting-started/install/)
- [Node.js](https://nodejs.org/) 22

## Building and testing

```bash
cargo build
cargo test --workspace
```

Run `meshx` from your checkout with `cargo run -- <command>`.

Before you open a pull request, run the same checks CI does:

```bash
cargo +nightly fmt -- --check
cargo clippy --workspace -- -D warnings
cargo test --workspace
```

CI also runs [cargo-machete](https://github.com/bnjbvr/cargo-machete) for
unused dependencies and, when dependencies change,
[cargo-deny](https://github.com/EmbarkStudios/cargo-deny)
(`cargo deny --workspace check`) for vulnerabilities, licenses and sources.

## Tests

**New functionality must come with tests, and a bug fix should come with a
test that fails without the fix.** Pull requests that change behaviour without
tests will be asked to add them.

- Unit tests go next to the code, in a `#[cfg(test)] mod tests` module.
- Integration tests go in [`tests/`](tests), with fixtures in
  [`tests/fixtures/`](tests/fixtures).
- Tests must pass on Linux, macOS and Windows: CI runs all three.

## Code requirements

A pull request is ready to merge when:

- it is formatted with `cargo +nightly fmt`, using the repository's `rustfmt.toml`;
- `cargo clippy --workspace -- -D warnings` reports nothing;
- it has the tests described above, and CI passes;
- any new dependency is needed, maintained, and has a license `deny.toml` allows;
- user-facing changes update the docs ([the CLI README](crates/meshx/README.md),
  `--help` text) and add a line to [CHANGELOG.md](CHANGELOG.md) under
  *Unreleased*.

## Pull requests

1. Fork the repository and create a branch from `main`.
2. Keep each pull request to one change. Separate refactoring from behaviour
   changes.
3. Write commit messages in the [Conventional Commits](https://www.conventionalcommits.org/)
   style used in the history: `feat:`, `fix:`, `docs:`, `test:`, `refactor:`,
   `chore:` or `build:`, then a short summary in the imperative, such as
   `fix: build on Windows by keeping meshx host to Unix`.
4. Open the pull request against `main` and describe what it changes and why.
   Link the issue it addresses.

A maintainer reviews every pull request before it is merged.

## License

MeshX is licensed under [Apache-2.0](LICENSE). As section 5 of that license
says, anything you submit for inclusion is licensed under the same terms,
unless you state otherwise.
