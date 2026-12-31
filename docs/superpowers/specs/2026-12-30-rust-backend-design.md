# Rust backend: design

Approved 2026-12-30.

## Why

Replace every server-side program with Rust in one go, to cut the app's RAM and storage footprint
(small shared VPS: 2 vCPU, 3.7 GB RAM, disk ~85% full). Answer latency is not a goal: it is spent in
the LLM.

## Goals

- `apps/api`, `apps/ingestion`, `evals` and `libs/server/core` are Rust; no NestJS, no Node at runtime.
- Same behaviour: routes, SSE events, cookies, environment variables, tables, CLI commands, chunks
  and hashes. The web app and the production database need no change.
- RAM and image size measured before and after, and recorded in `docs/rust-footprint.md`.

## Non-goals

- No collection of usage metrics or of any data about visitors.
- No schema change, no new endpoint, no change of model or prompt.
- `libs/shared/types` stays TypeScript: the browser uses it (package.json detection).

## Constraints

- An index built by the TypeScript ingestion stays valid: same chunk hashes, interchangeable
  embeddings (same quantized bge-small ONNX file, same cache layout). Work stops if vectors diverge.
- Never compile or ingest on the VPS: GitHub Actions builds the images, published on GHCR.
- 100% free; dependencies pinned by lockfile, third-party actions pinned by SHA.

## Approaches

1. API only, ingestion and evals stay TypeScript. Smaller, but retrieval exists twice.
2. **Everything at once (chosen by Steven).** One implementation of retrieval; ten docs adapters to
   port, made safe by comparing every output with the TypeScript code before deleting it.
3. Rust behind NestJS, route by route. Two services on a box short of RAM.

## How

- Cargo workspace at the root; crates sit where the TypeScript projects were, and Nx keeps the same
  project and target names through `project.json`.
- Axum, SQLx, reqwest, `ort` + `tokenizers`, `openidconnect`, `jsonwebtoken`.
- JavaScript regexes are ported verbatim through a small translator (`js_regex`), because chunk
  hashes depend on their exact semantics (ASCII `\w`, JS whitespace, UTF-16 lengths).
- `semver-sage-api migrate` applies the embedded migrations, so the app image is enough to deploy.

## Rollback

The database is unchanged, so going back is redeploying the previous image.
