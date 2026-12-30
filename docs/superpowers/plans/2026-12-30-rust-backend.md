# Rust backend implementation plan

**Goal:** port every server-side program to Rust with identical behaviour and a smaller footprint.

**Spec:** `docs/superpowers/specs/2026-12-30-rust-backend-design.md`

**Oracle:** until task 7, the TypeScript code runs next to the Rust code on the same inputs.

## Review focus

- Non-ASCII questions and docs: lengths and slices follow UTF-16, and never panic inside a character.
- Client disconnects mid-answer: the LLM call stops.
- The identity service is down at startup: the API still starts, sign-in fails cleanly, then recovers.
- A cold LLM: SSE pings keep the stream open; no headers timeout.
- A model file cut short by a crash is not kept in the cache.

## Tasks

- [x] 1. `libs/server/core`: versions, detection, scope, history, prompts, notices. Port the Vitest
  specs; compare with TypeScript over all golden questions.
- [x] 2. Embedder. Cosine with transformers.js >= 0.999 on golden questions and real chunks.
- [x] 3. Database, migrations, retriever, LLM providers.
- [x] 4. `apps/ingestion`: chunker, git, ten adapters, CLI. Same chunks and hashes on real docs;
  integration tests on Postgres.
- [x] 5. `apps/api`: ask, versions, health, static files, throttling, auth. `api-e2e` passes on both.
- [x] 6. `evals`: same scores as the TypeScript runner on the same index.
- [x] 7. Remove the TypeScript backend; Nx targets, npm scripts, Docker, compose, CI, docs.
- [x] 8. Measure RAM and image size before and after; full test run; draft pull request.
