FROM rust:1.99.0-slim-trixie@sha256:2752b332db73fdbb7dc576f06c82ed1f312005784ef913d7e04a28f5f55dc581 AS build
WORKDIR /src
COPY . .
RUN --mount=type=cache,id=aegent-mm-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=aegent-mm-git,target=/usr/local/cargo/git \
    --mount=type=cache,id=aegent-mm-target,target=/src/target \
    cargo build --release --locked -p aegent-mm-runner \
    && install -D -m 0755 target/release/aegent-mm /out/aegent-mm

FROM gcr.io/distroless/cc-debian13:nonroot@sha256:46bae1955087b0be4992274c775bbc94896c664fad4a45c0ab0cbbb6d4cf47ea
ARG REVISION=unknown
LABEL org.opencontainers.image.title="aegent-mm" \
      org.opencontainers.image.source="https://github.com/aetelierxyz/aegentism" \
      org.opencontainers.image.revision="${REVISION}"
COPY --from=build /out/aegent-mm /usr/local/bin/aegent-mm
WORKDIR /var/lib/aegent-mm
ENTRYPOINT ["/usr/local/bin/aegent-mm"]
CMD ["check", "/etc/aegent-mm/settings.toml"]
