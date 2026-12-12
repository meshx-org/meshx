# Fuzzing

Coverage-guided fuzz targets for the code that reads untrusted input, run with
[cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz) and libFuzzer.

| Target | What it reads |
| --- | --- |
| `control_frames` | The control channel: length-prefixed protobuf `ControlRequest`s from a controller. A request the host accepts must re-encode to the same request. |
| `wire_identity` | A workload identity from the controller, turned into the grant the host enforces (`host_control::identity::grant_from_wire`). |
| `control_endpoint` | `meshx host --control <endpoint>`. An endpoint that parses must parse again, unchanged, from how it is shown. |

The YAML and JSON parsers meshx uses, and Wasmtime, which runs the components,
are fuzzed by their own projects; these targets cover code meshx writes itself.

## Running a target

You need a nightly toolchain and cargo-fuzz:

```bash
rustup toolchain install nightly
cargo install cargo-fuzz --locked
```

From the repository root, seed the fuzz lockfile from the workspace's so the
targets build with the same dependency versions as a release, then run a
target:

```bash
cp Cargo.lock fuzz/Cargo.lock
cd fuzz
cargo +nightly fuzz run control_frames -- -max_total_time=60
```

Add a target's seeds, if it has any, as a second corpus directory:
`cargo +nightly fuzz run control_endpoint corpus/control_endpoint seeds/control_endpoint`.
Seeds are text only: protobuf targets start from an empty corpus.

## In CI

[`.github/workflows/fuzz.yaml`](../.github/workflows/fuzz.yaml) fuzzes each
target for 15 minutes on Sundays and Wednesdays, and keeps its corpus between
runs. A pull request that changes a target or the code it covers fuzzes each
target for a minute.

## When a target crashes

The run fails and uploads the crashing input as an artifact. Reproduce it with
`cargo +nightly fuzz run <target> <file>`.

If the crash could affect a running host, such as a panic or an unbounded
allocation on the control channel, treat it as a vulnerability: report it as
[SECURITY.md](../SECURITY.md) describes rather than in a public issue. Once it
is fixed, add the input as a unit test next to the code, so the fix is checked
on every platform CI runs.

## Adding a target

Add a file under `fuzz_targets/` and a `[[bin]]` entry in `Cargo.toml`, then add
the target to the matrix in the workflow. Fuzz the code that reads input from
outside the process; a target needs only `meshx`'s public API.
