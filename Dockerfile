# syntax=docker/dockerfile:1

FROM cgr.dev/chainguard/rust:latest-dev@sha256:569fb297efc053e09b3eef4bf75441cdcfebdf90d0a1131b00f424ee1b58054d AS chef
WORKDIR /src
ENV RUST_BACKTRACE=1

# tools; cargo-chef builds the dependencies in a layer of their own
USER root
RUN apk --no-cache add protoc protobuf protobuf-dev
ARG CARGO_CHEF_VERSION=0.1.78
RUN cargo install cargo-chef --version "${CARGO_CHEF_VERSION}" --locked --root /usr/local \
    && rm -rf "${CARGO_HOME:-/root/.cargo}/registry"
USER nonroot
# The built-in drivers and components build for wasm32-unknown-unknown and
# wasm32-wasip2, which this image's Rust can't target; build.rs builds them
# with this toolchain instead.
RUN rustup toolchain install stable --profile minimal --target wasm32-unknown-unknown --target wasm32-wasip2
ENV MESHX_DRIVERS_TOOLCHAIN=stable

# The recipe lists the manifests and lockfile, without any source code, so it
# changes only when the dependencies do.
FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS builder
# canary images pass CARGO_PROFILE=canary
ARG CARGO_PROFILE=release

# Dependencies: this layer is reused from the build cache until the recipe changes.
COPY --from=planner /src/recipe.json recipe.json
RUN cargo chef cook --profile "${CARGO_PROFILE}" --recipe-path recipe.json --bin meshx

# meshx itself. The target directory is removed in the same step, so the cache
# exports the binary and not another copy of the build output.
COPY . .
RUN cargo build --profile "${CARGO_PROFILE}" --bin meshx \
    && cp "target/${CARGO_PROFILE}/meshx" /src/meshx \
    && rm -rf target

# Release image
FROM cgr.dev/chainguard/wolfi-base:latest@sha256:bfabb3bc945076de490603cd5bd0592c5cc1ae32b5f98450816754a08bd0ab3b
RUN apk add --no-cache git
COPY --from=builder /src/meshx /usr/local/bin/meshx
ENTRYPOINT ["/usr/local/bin/meshx"]
