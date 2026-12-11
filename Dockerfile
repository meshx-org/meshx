# syntax=docker/dockerfile:1-labs

FROM cgr.dev/chainguard/rust:latest-dev@sha256:fa15bd29c20cc043da7fc6b31f4152e532a7c46e248ee72d0435970fd4baa0bb AS builder
WORKDIR /src
ENV RUST_BACKTRACE=1

# tools
USER root
RUN apk --no-cache add protoc protobuf protobuf-dev
USER nonroot

# dependencies cache
COPY Cargo.toml Cargo.lock rust-toolchain.toml rustfmt.toml ./
COPY --parents ./crates/**/Cargo.toml ./
RUN cargo fetch

# copy source code
COPY . .

# build static binary; canary images pass CARGO_PROFILE=canary
ARG CARGO_PROFILE=release
RUN cargo build --profile "${CARGO_PROFILE}" --bin meshx \
    && cp "target/${CARGO_PROFILE}/meshx" /src/meshx

# Release image
FROM cgr.dev/chainguard/wolfi-base:latest@sha256:b703df354bf5476e0acc2480d13de2fd91515d2fb817820ccadc7bc5585917d0
RUN apk add --no-cache git
COPY --from=builder /src/meshx /usr/local/bin/meshx
ENTRYPOINT ["/usr/local/bin/meshx"]