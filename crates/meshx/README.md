<br>
<br>
<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="../../docs/meshx_cli_logo_dark.svg">
    <img width="500" alt="MeshX CLI logo" src="../../docs/meshx_cli_logo_light.svg">
  </picture>
</p>

<br>

<p align="center">
  Build wasm components then deploy and manage them on MeshX Cloud
</p>

<br>

<div align="center">

[![License](https://img.shields.io/github/license/meshx-org/meshx)](https://github.com/meshx-org/meshx/blob/main/LICENSE)
[![Last Commit](https://img.shields.io/github/last-commit/meshx-org/meshx)](https://github.com/meshx-org/meshx)
[![Maintenance Status](https://img.shields.io/badge/maintenance-actively--developed-brightgreen.svg)](https://github.com/meshx-org/meshx)
[![Rust](https://img.shields.io/badge/rust-1.100+-orange.svg)](https://www.rust-lang.org)
[![Cargo](https://img.shields.io/badge/cargo-latest-blue.svg)](https://crates.io)
</div>

<p align="center">
  <strong>⚠️ Highly WIP - Broken builds on main are common</strong>
</p>

<br>
<hr />
<br>

The `meshx` CLI is a terminal wrapper around MeshX Cloud, designed to simplify interacting with MeshX Cloud's services from your terminal. It streamlines Wasm component development, deployment, and management by providing direct access to MeshX Cloud features in a familiar command-line interface.

## Features

- **Project Creation**: Generate new WebAssembly component projects from templates
- **Multi-Language Build System**: Compile components for multiple languages (Rust, Go, TypeScript)
- **Development Loop**: Built-in hot-reload development server (`meshx dev`)
- **OCI Registry Integration**: Push and pull components to/from OCI-compatible registries
- **Environment Health Checks**: Built-in diagnostics and system verification
- **Configuration Management**: Hierarchical configuration with global and project-level settings
- **Self-Updates**: Keep wash up-to-date with the latest features and fixes

## Installation

### From Source

```bash
git clone https://github.com/meshx-org/meshx.git
cd meshx
cargo install --path .
```

## Quickstart

Note: This quickstart requires the [Rust toolchain](https://www.rust-lang.org/tools/install) and the `wasm32-wasip2` target for Rust: `rustup target add wasm32-wasip2`

1. **Check your environment:**

   ```bash
   meshx doctor
   ```

2. **Create a new component:**

   ```bash
   meshx new https://github.com/wasmCloud/wasmCloud.git --subfolder templates/http-hello-world
   ```

3. **Build your component:**

   ```bash
   meshx -C ./http-hello-world build
   ```

4. **Start a development loop**

   ```bash
   meshx -C ./http-hello-world dev
   ```

5. **Keep meshx updated:**

   ```bash
   meshx update
   ```

## Commands

| Command            | Description                                                 |
| ------------------ | ----------------------------------------------------------- |
| `meshx auth`       | Authenticate with MeshX ID                                  |
| `meshx build`      | Build a Wasm component                                      |
| `meshx completion` | Generate shell completions                                  |
| `meshx config`     | View and manage meshx configuration                         |
| `meshx deploy`     | Deploy a manifest to MeshX Cloud                            |
| `meshx dev`        | Run manifests locally, reloading them when they change      |
| `meshx doctor`     | Check the health of your meshx installation and environment |
| `meshx host`       | Run a host that takes workloads from a controller           |
| `meshx inspect`    | Show a component's WIT imports and exports                  |
| `meshx new`        | Create a new project from a template or git repository      |
| `meshx oci`        | Push or pull Wasm components to or from an OCI registry     |
| `meshx render`     | Show what drivers render from manifests for a target        |
| `meshx update`     | Update MeshX to the latest version                          |
| `meshx wit`        | Manage WIT dependencies                                     |

_Run `meshx --help` or `meshx <command> --help` for detailed usage information._

## The manifest

`meshx dev`, `meshx render` and `meshx deploy` read a `meshx.co/v2` manifest, `meshx.yaml` by
default. Workloads are wash-runtime workloads. Resources are
[Score](https://docs.score.dev/)-style, and a workload reads a resource's
outputs as `${resources.<name>.<output>}`:

```yaml
apiVersion: meshx.co/v2
metadata:
  name: github-sync
workloads:
  sync:
    components:
      - name: sync
        image: file://./target/wasm32-wasip2/release/sync.wasm
        localResources:
          environment:
            GITHUB_TOKEN: ${resources.github-token.placeholder}
resources:
  github-token:
    type: egress-secret
    params:
      fromEnv: GITHUB_TOKEN
      destinations: [https://api.github.com]
```

[`schemas/manifest-v2.schema.json`](../../schemas/manifest-v2.schema.json)
describes the format; point your editor's YAML support at it to check a
manifest as you write it. `file://` paths are relative to the manifest.

A workload binds a resource's interfaces with `!ref <resource>` in
`hostInterfaces`, or `{ref: <resource>, name: <label>}` for a labeled import.

### Drivers

Drivers turn a manifest into what a target runs. A driver is a component that
implements `meshx:driver@0.1.0`
([`package.wit`](../../wit/driver/package.wit)); meshx runs it sandboxed,
with no network or files. One driver can serve many types, each described
with its own params, outputs and interfaces. meshx has one built in, which
serves these types for the `local` target that `meshx dev` runs (and for
`compose`, below):

| Type            | Kind     | For `local`                                                     |
| --------------- | -------- | --------------------------------------------------------------- |
| `service`       | workload | runs on the dev host                                            |
| `app`           | workload | served for a shell, and installed in the app catalog            |
| `http-server`   | resource | `wasi:http` ingress at `<app>.localhost`; outputs `url`, `host` |
| `http-client`   | resource | outgoing `wasi:http`; outputs the `url` it is given             |
| `records`       | resource | `meshx:query`, a SQLite database per resource                   |
| `blobstore`     | resource | `wasi:blobstore`, a directory per resource                      |
| `messaging`     | resource | `wasmcloud:messaging` in memory, within a workload              |
| `intents`       | resource | installs the routes of the apps that bind it in the app catalog |
| `egress-secret` | resource | a placeholder; the host sends the value only to `destinations`  |

A workload without `type` gets the one type that accepts what its components
export. A workload binds at most one `messaging` resource: it can publish and
request through it, and a handler subscribes to the `subjects` in the binding's
`config`. `schedule` has no local driver yet. A driver given with `--driver`
replaces the built-in one for the types it serves, and only those.

`meshx dev` runs an app catalog, the same app registry component a platform
runs, at `http://registry.localhost:<port>` on its address; point a shell's
registry URL there. It holds the apps of the session's manifests, their
handlers, intent filters and files, and is rebuilt each session. `records`
data stays between sessions; `meshx config cleanup --dev-data` removes it.

`meshx render` shows what the drivers make of your manifests without running
anything; `--out-dir` writes it out, and `--driver` tries a driver of your own.

### Docker Compose

`meshx dev` is the quick loop. To run the same manifests as a Docker Compose
project instead, with real backing services, render them for `compose`:

```sh
meshx render --target compose --out-dir deploy/ meshx.yaml other/meshx.yaml
cd deploy && docker compose up
```

`deploy/compose.yaml` has a `meshx` service, which runs the render with
`meshx run` (the same host, app catalog and file server as `meshx dev`, on
ports 8080 and 8081), and a service per backend the render needs:

| Type        | In the Compose project                                               |
| ----------- | -------------------------------------------------------------------- |
| `records`   | a schema per resource in one `postgres` service, kept in a volume    |
| `messaging` | a `nats` service, across workloads                                   |
| `blobstore` | a directory per resource in the `meshx` service's data volume        |
| the rest    | as for `local`, in the `meshx` service                               |

`deploy/meshx/` holds the render and copies of the `file://` components and
app files it uses, so the folder runs wherever Docker does. `egress-secret`
values aren't copied: one with `fromEnv` passes the variable through from the
shell that runs `docker compose`, and one with `fromFile` is mounted read-only
from where it is, which ties the project to this machine. The project does
hold the passwords of the services it starts, and `meshx/seed`, which they
derive from: keep it as private as their data.

The project is plain Compose: add services or a `compose.override.yaml` as you
like. Rendering again replaces `compose.yaml` and `meshx/` and keeps the seed,
so the services' passwords stay the same; a render that fails changes
nothing. If a workload fails to start, `meshx run` stops and the `meshx`
service exits. `--image` picks the meshx image the project runs. `hostPath`
volumes aren't supported for `compose` yet.

### Overrides

An overrides file is a partial manifest that `meshx dev` and `meshx render`
merge into a manifest before using it, the way kustomize patches a resource.
Use it to run a manifest locally without editing it: a local build instead of
the published image, or a value an environment would otherwise supply.
`meshx deploy` never applies overrides, and deploying a directory skips
`*.overrides.yaml` files.

A manifest's own overrides sit beside it (`meshx.yaml` takes
`meshx.overrides.yaml`) and apply whenever the file exists, so you can keep
the file out of version control. `--overrides <file>` applies another file to
the app its `metadata.name` names; give it once per file. A manifest's own
overrides apply first, then the given ones in order, and `meshx dev` reloads
when any of them changes. `meshx render` lists the overrides it applied, a
`compose` render included. Relative paths in any overrides file, such as
`file://` images, are relative to the manifest, not to the overrides file.

```yaml
# meshx.overrides.yaml, beside the manifest
workloads:
  server:
    components:
      - name: server
        image: file://./target/wasm32-wasip2/release/server.wasm
resources:
  issuer:
    params: { url: http://id.localhost:8080 }
```

The merge is JSON Merge Patch ([RFC 7396](https://www.rfc-editor.org/rfc/rfc7396)),
what `kubectl patch --type merge` does: maps merge key by key, `null` removes
a key, and any other value, a list included, replaces what was there. So an
override of one component restates the workload's whole `components` list.

### Shell Completion

#### Zsh

For zsh completion, please run:

```shell
mkdir -p ~/.zsh/completion
meshx completion zsh > ~/.zsh/completion/_meshx
```

and put the following in `~/.zshrc`:

```shell
fpath=(~/.zsh/completion $fpath)
```

Note if you're not running a distribution like oh-my-zsh you may first have to enable autocompletion (and put in `~/.zshrc` to make it persistent):

```shell
autoload -Uz compinit && compinit
```

#### Bash

To enable bash completion, run the following, or put it in `~/.bashrc` or `~/.profile`:

```shell
. <(meshx completion bash)
```

#### Fish

The below commands can be used for fish auto completion:

```shell
mkdir -p ~/.config/fish/completions
meshx completion fish > ~/.config/fish/completions/meshx.fish
```

#### Powershell

The below command can be referred for setting it up. Please note that the path might be different depending on your
system settings.

```shell
meshx completion powershell > $env:UserProfile\\Documents\\WindowsPowerShell\\Scripts\\meshx.ps1
```

## Running a host

`meshx host` runs a host whose workloads are started and stopped by a
controller over vsock, a Unix socket or a Windows named pipe:

```bash
meshx host --control vsock:5000
```

See `meshx host --help` for the transports and runtime flags.

## Regenerate Cloud OpenAPI

```bash
openapi-generator-cli generate -g rust -o crates/meshx-client -i openapi.yaml --additional-properties=packageName=meshx_client,packageVersion=<version-here>
```

## Documentation

- [WebAssembly Component Model](https://component-model.bytecodealliance.org/) - Learn about the component model
- [WASI 0.2 (Preview 2)](https://github.com/WebAssembly/WASI/tree/wasi-0.2) - WebAssembly System Interface
- [wasmCloud Documentation](https://wasmcloud.com/docs) - Learn about wasmCloud
- [Contributing Guide](https://github.com/meshx-org/meshx/blob/main/CONTRIBUTING.md) - How to contribute to this project

## Attribution

This project is a derived work of the [wasmCloud Shell (wash)](https://github.com/wasmcloud/wash) project, originally created and maintained by the wasmCloud Maintainers. We are grateful for their foundational work that made this project possible.

## License

Apache-2.0

This project maintains the same Apache 2.0 license as the original wash project. See the [LICENSE](https://github.com/meshx-org/meshx/blob/main/LICENSE) file for details.
