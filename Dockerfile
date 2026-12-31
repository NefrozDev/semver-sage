# syntax=docker/dockerfile:1

# ---- web: the Angular build ----
# The lockfile is written by npm 11 (package.json "packageManager"); npm 10 reads it as out of sync.
FROM node:22-bookworm-slim AS web
RUN npm install -g --ignore-scripts npm@11.6.0
WORKDIR /app
ENV NX_DAEMON=false NX_NO_CLOUD=true
COPY package.json package-lock.json ./
RUN npm ci --ignore-scripts
COPY . .
RUN npm run nx -- run web:build

# ---- the Rust binaries ----
# trixie: the prebuilt ONNX Runtime linked into them needs its glibc.
FROM rust:1.100.1-trixie AS rust
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY apps ./apps
COPY evals ./evals
COPY libs/server ./libs/server
COPY db ./db
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/src/target \
    cargo build --release --locked -p semver-sage-api -p semver-sage-ingestion \
    && mkdir -p /out/cache/models \
    && cp target/release/semver-sage-api target/release/ingestion /out/

# ---- ingestion: docs ingestion CLI (needs git) ----
FROM debian:trixie-slim AS ingestion
RUN apt-get update && apt-get install -y --no-install-recommends git ca-certificates \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /app
ENV MODEL_CACHE_DIR=/app/.cache/models REPO_CACHE_DIR=/app/.cache/repos
COPY --from=rust /out/ingestion /usr/local/bin/ingestion
ENTRYPOINT ["ingestion"]
CMD ["status"]

# ---- app: the API, which also serves the Angular build ----
# Kept last: hosts that build the default target (e.g. Hugging Face Spaces) get the app.
# No shell nor package manager in there: `migrate` is a command of the API itself.
FROM gcr.io/distroless/cc-debian13 AS app
WORKDIR /app
ENV PORT=3000 \
    STATIC_DIR=/app/web \
    MODEL_CACHE_DIR=/app/.cache/models
COPY --from=rust /out/semver-sage-api /usr/local/bin/semver-sage-api
COPY --from=web /app/dist/apps/web/browser ./web
# Unprivileged, with the uid that owns the model cache of existing deployments.
COPY --from=rust --chown=1000:1000 /out/cache ./.cache
USER 1000:1000
EXPOSE 3000
ENTRYPOINT ["semver-sage-api"]
