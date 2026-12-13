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
- `meshx dev` runs manifests locally, reloading when one changes. It renders
  them with meshx's built-in `local` drivers and applies the result: services
  run on its host, egress secrets bind to their application's workloads, and
  apps' components and files are served on a files listener
  (`--files-address`, by default the next port). Apps, their intent filters
  and files are installed in an app catalog it runs at
  `registry.localhost`, which a shell reads as it reads a platform's. Several
  manifests can run together and share resources by `id`.
- `meshx render` runs drivers over manifests for a target (`--target`, `local`
  by default) and shows or writes (`--out-dir`) what the target would apply.
  `--driver` adds driver components, which take precedence over built-in ones.
- `meshx render --target compose --out-dir <dir>` writes a Docker Compose
  project: a `meshx` service that runs the render with the new `meshx run`,
  plus Postgres for `records` and NATS for `messaging`. The project holds
  copies of the `file://` components and app files it uses; egress secrets
  are passed through from the environment or mounted, never copied. Drivers
  add backing services with the new `compose-service` artifact kind.
- `meshx dev` and `meshx render` apply overrides: partial manifests merged in
  with JSON Merge Patch. A manifest's `<name>.overrides.yaml` beside it applies
  when it exists, and `--overrides <file>` applies a file to the app its
  `metadata.name` names. `meshx deploy` doesn't apply them.
- `meshx deploy` deploys a manifest to MeshX Cloud.
- `meshx-query-store`, the `meshx:query@0.2.0` host plugin for wash-runtime:
  components claim tables and query them on SQLite, Postgres or MySQL.
  `meshx dev` serves it with SQLite.
- The app registry component (`components/app-registry`): the app catalog
  over `meshx:query`, served as a REST API. meshx embeds it for `meshx dev`.
- Manifests use `apiVersion: meshx.co/v2`, described by
  `schemas/manifest-v2.schema.json`: wash-runtime workloads by name, and
  Score-style resources whose outputs a workload reads as
  `${resources.<name>.<output>}`, and binds with `!ref`. One manifest is one
  package; a package's `metadata` is checked against the schemas its drivers
  declare.
- A built-in driver for the `local` and `compose` targets, one component serving `service`,
  `app`, `intents`, `http-server`, `http-client`, `records`, `blobstore`,
  `messaging` and `egress-secret`. `schedule` has no local driver yet. With an `egress-secret`,
  a component gets a placeholder, and the host sends the real value only to
  the secret's destinations.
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
