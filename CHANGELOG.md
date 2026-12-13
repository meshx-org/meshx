# Changelog

All notable changes to MeshX are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/). Releases are tagged `meshx-vX.Y.Z`.

Each release lists fixed vulnerabilities under **Security**, with their
advisory or CVE IDs, so you can tell whether you need to upgrade.

## [Unreleased]

### Added

- `meshx host` runs a host that takes workloads from a controller. It connects
  over Unix sockets, Windows named pipes (`pipe:` and `listen-pipe:`) or, from
  inside a Linux VM, vsock (the default `vsock` cargo feature).
- `meshx inspect` shows a component's WIT imports and exports.
- `meshx oci` pushes and pulls Wasm components to and from OCI registries.
- `meshx wit` manages WIT dependencies.
- `meshx dev` runs a manifest's workloads locally, reloading them when the
  manifest changes.
- `meshx deploy` deploys a manifest to MeshX Cloud.
- Manifests use `apiVersion: meshx.co/v2`, described by
  `schemas/manifest-v2.schema.json`: wash-runtime workloads by name, and
  Score-style resources whose outputs a workload reads as
  `${resources.<name>.<output>}`. `meshx dev` reads `meshx.yaml` by default and
  provisions `egress-secret` resources: a component gets a placeholder, and the
  host sends the real value only to the secret's destinations.
- The `meshx` library runs render drivers (`meshx::driver`): components that
  implement `meshx:driver@0.1.0` and render a manifest's resources and
  workloads for a target. Each call gets a fresh instance with a time and
  memory limit, and deterministic WASI stand-ins. A driver that imports more
  than the contract allows, including a provision driver, is refused when it
  loads.
- `meshx auth` signs in with MeshX ID.
- `meshx new`, `build`, `config`, `completion`, `doctor` and `update`.

### Changed

- Runs components with wash-runtime 2.13.1.
- Uses rustls for TLS instead of the platform's native TLS library.
- Builds only the wash-runtime plugins meshx uses, so it compiles faster and the
  binary is smaller.

### Removed

- `wasi:webgpu`: the `meshx host --wasi-webgpu` flag and the `dev.wasi_webgpu`
  setting. A config that still sets it loads, with a warning that it has no
  effect.

### Fixed

- meshx builds and runs on Windows.

[Unreleased]: https://github.com/meshx-org/meshx/commits/main
