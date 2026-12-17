# Stage 1: Build embedded React dashboard
FROM node:22-slim AS web-builder
WORKDIR /src/web
COPY web/package.json web/package-lock.json ./
RUN npm ci
COPY web/ ./
RUN npm run build

# Stage 2: Build single static-style Rust binary with embedded UI
FROM rust:1.94-slim-bookworm AS rust-builder
WORKDIR /src
RUN apt-get update && apt-get install -y --no-install-recommends pkg-config && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml Cargo.lock ./
COPY crates/ ./crates/
COPY --from=web-builder /src/web/dist ./web/dist
RUN cargo build --release --locked --bin failuremode && mkdir /empty-data

# Stage 3: Minimal distroless runtime image (non-root sidecar or Central Hub)
FROM gcr.io/distroless/cc-debian12:nonroot
# /data belongs to the non-root user (65532), so the default command can create its database
# there with or without a volume mounted on it.
COPY --from=rust-builder --chown=65532:65532 /empty-data /data
WORKDIR /data
USER 65532:65532
COPY --from=rust-builder /src/target/release/failuremode /usr/local/bin/failuremode
EXPOSE 4318 4319 4320
ENV FAILUREMODE_DB=/data/failuremode.db
ENTRYPOINT ["/usr/local/bin/failuremode"]
CMD ["server", "--host", "0.0.0.0", "--port", "4319", "--db", "/data/failuremode.db"]
