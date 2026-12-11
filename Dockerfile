# syntax=docker/dockerfile:1-labs

FROM cgr.dev/chainguard/rust:latest-dev AS builder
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
FROM cgr.dev/chainguard/wolfi-base
RUN apk add --no-cache git
COPY --from=builder /src/meshx /usr/local/bin/meshx
ENTRYPOINT ["/usr/local/bin/meshx"]