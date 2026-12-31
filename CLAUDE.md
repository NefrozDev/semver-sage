# Semver Sage — Project Context

## What it is
Semver Sage is a portfolio project: a RAG (retrieval-augmented generation) assistant that answers
questions about the most popular JavaScript frameworks **for any version**, with citations to the
exact doc page of that version. Most docs sites only show the latest version; this tool answers
"how did this work in Angular 12?" or "what changed in Next.js routing between 12 and 14?".

Frameworks indexed: Angular, React, Vue, Node.js, Express, NestJS, Next.js, Nuxt, Svelte,
TypeScript. AngularJS (1.x) is recognized but deliberately not indexed (see Current state).

## Hard constraint: 100% free
No paid services. Everything must run locally for free (Docker + local models), with optional free
tiers for a hosted demo. No AWS or other paid cloud.

## Key features (all implemented)
1. **Version-scoped answers**: retrieval is filtered by framework + version.
2. **package.json upload**: detect the user's installed versions and scope answers to them.
3. **"What changed?" mode**: retrieve the same topic from two versions and compare.
4. **"Since when?" questions**: e.g. "since when does Node have built-in fetch?": a history search
   over every indexed version finds the oldest docs mentioning the subject (see Retrieval pipeline).
5. **Citations** on every answer (doc URL + section + version range).
6. **Optional sign-in with the Synapse account** (the `synapse-auth` identity service shared by every
   Synapse Engineering app): the header shows who is signed in; asking never needs an account.

## UI concept
An illustrated **sage** (vector SVG, no pixel art) with three poses: **idle**, **reflecting**
(while searching: levitates, eyes glowing blue) and **talking** (while the answer streams: starts
with a burst of light from the crystal: glow, rays, shockwave, halo flash). On arrival: idle for
0.5 s (2 s was too slow for the user), he waves hello once, and only then speaks the greeting
(the sage's `greeted` output starts it, ~3.1 s after load; the user wanted the wave first, then
the speaking). No wave once a question was asked (`greet` input); with reduced motion, no wave
and the greeting starts at once. Answers
appear in a card with a typewriter effect; citations carry version badges. Calm modern look:
Fraunces + Inter (+ JetBrains Mono for code), light and dark themes following the system setting.
The fonts are served by the app itself (Fontsource packages, listed in `styles` of
`apps/web/project.json`): they used to come from Google Fonts, which sent every visitor's IP
address to Google without consent. The page loads nothing from any other origin.

## Tech stack
- **Monorepo:** Nx (integrated, `angular-monorepo` preset); the backend is a Cargo workspace whose
  crates live in the same project folders, with Nx targets that call `cargo`
- **Frontend:** Angular 22 (SCSS, esbuild, no SSR, signals): `apps/web`
- **API:** Rust, axum: `apps/api` (served at `http://localhost:3000/api`, proxied from web)
- **Ingestion:** Rust CLI (clap): `apps/ingestion` (git checkout → chunk → embed → store)
- **Libraries:** `libs/shared/types` (TypeScript, for the web app: API types, package.json detection),
  `libs/server/core` (Rust: config, DB, question detection, embedder, retriever, LLM providers,
  prompts). `libs/server/core/src/types.rs` mirrors `libs/shared/types/src/lib/types.ts`: change
  both (`apps/api-e2e` checks them against each other)
- **Database:** Postgres + pgvector (Docker Compose); exact vector search, no ANN index
- **Embeddings:** bge-small-en-v1.5 (384d) q8 ONNX via ONNX Runtime (`ort`), in process
- **LLM:** Ollama locally (llama3.2:3b); provider adapter so an OpenAI-compatible free tier or
  bring-your-own-key can be plugged in for a hosted demo
- **CI:** GitHub Actions (lint/test/build, integration, Playwright, SonarQube, RAG evals, weekly
  re-ingest)
- **Tests:** `cargo test` for the backend (unit, integration against a test database), Vitest for the
  web app and the API end-to-end tests (`apps/api-e2e`), Playwright for browser end-to-end (`apps/web-e2e`, mocked API), golden-set
  evals (`evals/`)
- **Code quality:** SonarQube Cloud (free organization), scanned from CI; no self-hosted server

## Data sources (one module per framework in `apps/ingestion/src/sources/`)
Docs repos without release tags are indexed from **dated snapshots**: the repo as it stood just
before the next release (`commit_before` in `git.rs`, `snapshot_sources` in `sources/snapshots.rs`;
dates are hardcoded npm publish dates).
- Node.js: `nodejs/node` → `doc/api/`: last tag of the stable 0.x lines (0.2 is one page,
  `doc/api.markdown`; 0.4–0.12), then of each major (1–3 are io.js, cited on iojs.org)
- React: 0.3–15.6 from `facebook/react` `docs/` (Jekyll) at each minor's last tag, cited on GitHub
  (0.14.10 and 15.7.0 are 2020 security releases without docs); 16.0–16.14 from `reactjs/react.dev`
  history snapshots, cited on `16.reactjs.org`; ref `v17.0.2` (Gatsby-era `content/docs`), branch
  `v18`, `main` (19)
- Vue: `vuejs/vuejs.org` branches `0.10`/`0.11`/`0.12` (`source/`; 0.11/0.12 cited on
  011/012.vuejs.org, 0.10 on GitHub) and `1.0` (1) + `vuejs/v2.vuejs.org` (2) + `vuejs/docs` (3);
  each only holds its latest docs
- Angular: `angular/angular` at major tags (`aio/content/guide`, later `adev/...`); Angular 2 from
  the old `angular/angular.io` repo at a fixed commit; there is no Angular 3
- Next.js: 1–8 are the README at each major's last tag (`readme_path`: renamed, then moved to
  `packages/next/` in 8), one page with URL path `readme`; `vercel/next.js` → `docs/` at tags from 9
  (1–12 cited on GitHub)
- Nuxt: `nuxt/docs` snapshot before 2.0.0 (1, cited on GitHub) + `nuxt/website-v2` (2) +
  `nuxt/nuxt` → `docs/` (3+)
- Express: 1–2 from `expressjs/express` `docs/*.md` at tags 1.0.8/2.5.11 (cited on GitHub);
  `expressjs/expressjs.com` `main`, per-major folders (`/en/3x`, `/4x`, `/5x`)
- NestJS: `nestjs/docs.nestjs.com`: master snapshots for 4–9 (4 from the Angular page templates
  `src/app/homepage/pages`, converted by `html_to_markdown` with code from the components' getters;
  markdown from February 2019), one branch per past major from 10, master for the latest. Every
  version uses the docs.nestjs.com route as URL path; GitHub-cited ones link the file via `{source}`
- A version's base URL may hold a `{source}` placeholder (`SOURCE_PLACEHOLDER`, `citation_url` in
  `retriever.rs`): the citation links the chunk's source file instead of base + URL path, so a site
  route can stay the URL path (and dedupe) for versions only on GitHub
- Svelte: `sveltejs/v2.svelte.dev` (archived old site: snapshot for 1, head for 2, on GitHub) +
  `sveltejs/svelte` at tags (`v3.x`, `svelte@5.x`)
- TypeScript: 1–2 from `microsoft/TypeScript-Handbook` snapshots; 3+ from
  `microsoft/TypeScript-Website` history snapshots (one per major)

## Core design: dedupe across versions
Most pages barely change between versions, so each chunk is stored and embedded once with a range.
- Chunk hash = sha256(url path + section + normalized text). Url paths must be identical across
  versions to dedupe (that's why TypeScript cites GitHub for every version; Express doesn't dedupe
  across majors because its URLs contain the version).
- Versions stored as integers `major*1e6 + minor*1e3 + patch` in `first_version_num` /
  `last_version_num`.
- Ingest versions in order; if the hash exists, extend the range, else insert.
- Query filter: `first_version_num <= v AND last_version_num >= v`.
- Each **major** is indexed at its newest release, except React 0.x/15.x/16.x, Node 0.x and Vue 0.x
  (one version per minor). A bare major in a request ("React 16", "16.x") maps to the newest indexed version of that
  major (`requested_version_num` in `scope.rs`), an exact one to the closest indexed version below.
- Adding an older or in-between version needs `rebuild <fw>` (re-ingests in order, reusing
  embeddings parked in `embedding_reuse`).

## Retrieval pipeline
query → detect framework + version (from question, pickers or package.json) → exact vector search
restricted to that version → top 6 → LLM answer with citations, streamed (SSE) to the frontend.

**"Since when?" mode** (added 2026-10-28, after "When did interceptors arrive in NestJS?" got "12"
in prod: the search only saw the latest version and chunk ranges say when a text appeared, not the
feature). `is_since_when_question` / `since_topics` (`detect.rs`) → `Retriever::search_history`
(`history.rs`): top 60 vector hits over all versions ≤ scope; evidence = within 0.07 of
the best AND naming the subject (in a title, else in the text; product names like "Angular
Elements" tried first); then a literal search for older evidence on the same pages, and on any page
for API names (`getServerSideProps`). Oldest evidence + closest hits (one per section and version),
oldest first. The API writes the verdict line itself (`since_answer_start`: "**Since Node.js 16.**",
"**At least since NestJS 4**, the oldest docs indexed.") and the 3B LLM only describes the oldest
excerpt: asked how a feature "evolved", it invented milestones. The verdict is sent with the LLM's
first token (or alone if the LLM fails): sent before it, the UI switched to "speaking" while the
cold model took ~100 s to start, and users saw an answer that "never stopped talking". Scope event
carries `history`; the web shows "<Framework> X–Y history" + "First found in …". Measured by
`npm run eval:since`.

Decided 2026-10-25 from the evals: full-text search (RRF) and a cross-encoder reranker were dropped
(97.7% vs 95.9% hit@5 for ~5.4 s per question on CPU), and the HNSW index too (approximate results
cost recall on large scopes; one version is at most ~6k chunks). Record:
`evals/results/hybrid-rerank-ablation.md`.

## Current state
Since 2026-12-30 the whole backend is Rust (branch `claude/trusting-pasteur-kqokp3`): API, ingestion,
evals and server core replaced their NestJS/Node.js versions in one change, to use less memory and
disk; measures in `docs/rust-footprint.md`, design in `docs/superpowers/`. Nothing else moved: same
database (no migration), environment variables, routes, cookies, commands and model files, so going
back is redeploying the previous image. Chunks, scopes, prompts and embeddings were compared with
the TypeScript code's before it was removed: identical (embeddings: cosine ≥ 0.999999).

PRs #1–#10 are merged into `main` (#7 `feat/answer-robustness`: SSE keep-alive, ingestion
typecheck fix, "since when?" mode, NestJS URL fix, round 3 of older docs; #8
`fix/since-when-followups`: Sonar S8786 in the Nest 4 converter, "never stops talking" fix; #10
`feat/sage-animations`: wave hello then greeting, levitation with glowing eyes, bigger burst, the
sage card clips its overflow, room next to the version ranges; merge `c2529ed`). Branch
`feat/calmer-speech` (pushed, PR to open): typewriter at ~50 chars/s, slower talking gestures,
eased return to standby, staff hand gripping the staff, crossfades between poses (component style
budget raised to 10/12 kB). **Production runs it** (see Production below); after the merge, put
the VPS back on `main` (`git checkout main && git pull`, no rebuild). Local data = production data
(138 versions). The local Docker app
(:8080) must be rebuilt (`docker compose build app && docker compose up -d --no-deps app`) to show
code changes: it once served a 41-hour-old image and hid the new wave.

Indexed locally and in production (138 versions, 86,109 chunk rows, 188,493 version-chunks,
232 MB; 2026-10-28):
Angular 2–22, Express 1–5, NestJS 4–12, Next.js 1–16, Node 0.2/0.4/0.6/0.8/0.10/0.12 + 1–26,
Nuxt 1–4, React 0.3–19 (35 versions: every 0.x, 15.x and 16.x minor, then 17–19), Svelte 1–5,
TypeScript 1–6, Vue 0.10/0.11/0.12 + 1–3: every framework back to its oldest docs we know of
(NestJS 1–3 had no docs site; Express 1.0.8 docs are the oldest in its repo). Evals: hit@5 95.9%,
MRR 0.844 (at baseline); "since when?" 64/64. AngularJS questions get a fixed "AngularJS is a
separate framework" answer (`notices.rs`), no search or LLM.
- `docker-compose.yml`: full stack (Postgres, migrate, Ollama + model pull, app on :8080);
  `ingestion` service under the `tools` profile. `Dockerfile` targets: `ingestion`, `app`
  (last; distroless, no shell: `migrate` runs the app image with the `migrate` argument).
- `db/migrations/`: 001 `doc_versions` + deduplicated `chunks`, 002 `embedding_reuse`, 003 drop
  full-text, 004 drop the HNSW index.
- `libs/server/core`: config (`.env` via `dotenvy`), sqlx pool, migrations (compiled into the
  binaries), `Embedder`,
  `Retriever` (exact vector search + version filter; `search_unfiltered` is the eval baseline),
  scope/comparison resolution, LLM providers (Ollama, OpenAI-compatible), prompts, fixed notices.
  `create_pool` turns named prepared statements off: their generic plan made searches 7x slower.
  `js.rs` (`re!`, `trim`, `truncate_utf16`…) keeps the JavaScript meaning of regexes, white space and
  lengths: the index was built with it, and a chunk's hash depends on it. `embed.rs` cuts long texts
  like transformers.js did (after `[SEP]` is added): changing it means re-embedding everything.
- `apps/ingestion`: CLI (`migrate | versions <fw> | ingest <fw|all> | rebuild <fw> | reset <fw> |
  status`). Checkouts are sparse and accept any ref incl. SHAs (needed on Windows: path-length
  limits); a cached checkout already at the remote commit (`git ls-remote`) is not re-fetched
  (on Windows git can't overwrite an identical read-only pack). Files are allowed among the
  sparse paths (`--skip-checks`; Node 0.2 is one file). `ingest.rs` takes the docs source as a trait
  so tests can swap it.
- `apps/api/src/auth`: sign-in with the Synapse account (OpenID Connect, confidential client
  `semver-sage`, code flow + PKCE via the `openidconnect` crate; config from `PUBLIC_URL`, `OIDC_ISSUER`,
  `OIDC_CLIENT_ID`, `OIDC_CLIENT_SECRET`, defaults = synapse-auth's development clients file).
  `GET /api/auth/login|callback|session`, `POST /api/auth/logout` (Origin/Referer must be
  `PUBLIC_URL`), and two server-to-server calls from the identity service:
  `backchannel-logout` (logout token) and `account-deleted` (signed `application/secevent+jwt`
  notice, `Body::Notice` in `http.rs`), both checked with `jsonwebtoken` against the service's keys.
  Sessions: migration 005 `sessions` (SHA-256 of the cookie token, sub, username, oidc_sid; 30
  days), the only personal data kept. The web's `account-menu` shows "Sign in" or "Signed in as
  …", Account, Sign out; it renders nothing while the API is down. `/api/auth/session` always
  answers 200 (`username: null` when nobody is signed in) so anonymous visits log no error; the
  web asks it once (`auth-session.store.ts`) for the menu and the footer.
  Terms of use and privacy policy: Semver Sage has none of its own. Those of the Synapse account
  (synapse-auth's `/terms`) cover every Synapse Engineering app; the footer's `terms-link/` opens
  them in a new tab, next to the session's `accountUrl` (`https://auth.synapseengineering.dev/terms`
  until the API answers, or when it is down). They state facts about Semver Sage (questions
  discarded once answered, package.json read in the browser, 30-day session and 10-minute sign-in
  cookies, OVH hosting, nothing loaded from third parties): when one of them changes here, update
  synapse-auth's terms in the same breath.
  Production: the identity service reaches the app as `http://semver-sage-app:3000` over the
  mailcow network (its clients file), and the app reaches the service through its public URL.
- `apps/api`: `POST /api/ask` (SSE: scope → citations → tokens → done; compare mode adds a
  `compare` scope, "since when?" mode a `history` one and the verdict with the LLM's first token),
  request validation (`ask.rs`), the answer itself (`answer.rs`), throttled per IP
  (`throttle.rs`, in memory); retrieval and LLM are traits, faked in tests;
  serves the web build when `STATIC_DIR` is set. Sends `: ping` SSE comments every 15 s: nginx
  (60 s `proxy_read_timeout`) was cutting streams at 62 s while a cold model warmed up. Measured
  in prod through nginx after the fix (2026-10-27, cold llama3.2:3b): first token at 182 s, answer
  done at 239 s. Clients must skip non-`data:` frames. Ollama `num_ctx` left at its 4096 default:
  prompts use 1.4–1.7k tokens, never truncated.
- `apps/web`: signal store reading the SSE stream (`sage.store.ts`), SVG sage with
  idle/reflecting/talking poses and a wave hello (`sage/`; Vitest spec, plus Playwright for the
  animations), typewriter answer card (`answer-card/`), citation cards
  with version badges (`citation-list/`), framework/version/compare pickers and package.json
  upload (`ask-form/`). Shows "API unreachable" instead of failing when the API is down.
- `evals/`: 171 golden questions over all ten frameworks; metrics hit@k, MRR, version precision
  (LLM-judge faithfulness optional). `npm run eval` (ablation), `--check` (labels exist in index),
  `--assert` (vs `baseline.json`), `--answers N --judge`. Results in `evals/results/latest.md`.
  `evals/golden-since/`: 64 "since when?" questions (40 tuning, 24 holdout; expected = oldest
  indexed docs covering the subject, so adding older versions can move them back: check the
  evidence first), `npm run eval:since [--assert]` → `evals/results/since.md`. The CI eval job
  ingests Vue only and runs both.
- Tests:
  - unit tests next to the code (`mod tests` in Rust, `*.spec.ts` in TypeScript);
  - integration (`npm run test:integration`): `apps/ingestion/tests/ingest.rs` and
    `apps/api/tests/http.rs` (HTTP, sessions, a fake identity service that signs real tokens). Each
    creates and migrates its own database next to `TEST_DATABASE_URL`;
  - `apps/api-e2e` (Vitest against the running API; no LLM needed);
  - `apps/web-e2e` (Playwright, `/api` mocked via `page.route`; served from the
    production build by `static-server.mjs`).
    `src/a11y` holds the WCAG 2.2 AA checks on every state of `support/screens.ts`: axe in the
    light and dark themes, the keyboard (each focus stop has an indicator at 3:1 and is not
    hidden), reflow and text spacing at 320px, and motion. The sage's idle loops end within
    five seconds (2.2.2); reflecting and talking loop only for as long as the wait or the
    typing, which Stop and "Show the whole answer" end. A new state goes into `screens.ts`.
    Screen readers and the wording of texts still need a manual check. `privacy.spec.ts` fails
    if any state requests another origin than the app's, and checks the fonts come from it;
    `static-server.mjs` serves `.woff2`/`.woff` with their font types.
  The Vitest Nx plugin only infers `test` from `vitest.config.*`, so the e2e config has another name
  on purpose.
- Coverage: `npm run test:coverage` (unit + integration; needs Postgres and
  `cargo install cargo-llvm-cov`) -> `coverage/lcov.merged.info` (TypeScript), `coverage/rust.info`.
- SonarQube Cloud (org `nefrozdev`, project `NefrozDev_semver-sage`, public, so issues can be read
  from `https://sonarcloud.io/api/issues/search?componentKeys=NefrozDev_semver-sage` without a
  token; add `&pullRequest=N` for a PR): keys in `sonar-project.properties`; `test:coverage` runs
  `tools/merge-coverage.mjs` (lcov with repo-relative paths); CI scans with
  `SonarSource/sonarqube-scan-action` pinned by SHA. CI analysis needs the `SONAR_TOKEN` secret
  and Automatic Analysis off; until then only Automatic Analysis runs (no coverage, and it
  ignores `sonar-project.properties`, so `.github/`, `Dockerfile` and e2e files get analyzed too).
  Check from the public APIs: the `sonarqube` job's annotations
  (`api.github.com/repos/NefrozDev/semver-sage/check-runs/<job id>/annotations`) say "The
  SONAR_TOKEN secret is not set" when it skips; an analysis landing seconds after a push is the
  automatic one, a CI one comes after the tests (minutes).
- Supply chain (Sonar rules): `npm ci --ignore-scripts` everywhere, no `npx` in CI/Docker (use
  `npm run nx -- ...`, `npm run playwright:install`), third-party actions pinned by SHA. Regexes
  must stay linear (S8786): trim with `trimChar` or `trimEnd()` instead of `^x+|x+$`.
- CI: `.github/workflows/ci.yml` (check, integration, e2e, sonarqube; the last two with a pgvector
  service), `evals.yml`, `reingest.yml` (weekly; skipped until the `DATABASE_URL` secret exists).
- Production: the `docker compose` stack on an OVH VPS (ssh alias `ovh-vps`, checkout in
  `~/semver-sage`, ports bound to 127.0.0.1 via `.env`, plus an untracked
  `docker-compose.mailcow.yml` override on the server). Small shared box (2 vCPU, 3.7 GB RAM, disk
  ~85% full): never ingest there; ingest locally and restore a data dump (see Commands). The
  HF Spaces + Neon + Groq guide in `docs/DEPLOY.md` is an unused alternative. Since 2026-10-28 it
  runs `feat/calmer-speech` (`8eb049b`, deployed 2026-10-28 05:27) with the 138-version
  data (236 MB); the 119-version data is kept in `/tmp/semver_sage_backup_before_v3.dump` on the
  server until the next refresh. Checked through the public URL: "When did interceptors arrive in
  NestJS?" → "At least since NestJS 4"; a "since when?" answer's first token (with the verdict)
  came at +183 s with a model cold after the restart, `done` at +196 s, then the stream closed.

## Next steps (in order)
1. Switch SonarQube Cloud to CI analysis (`SONAR_TOKEN` secret, Automatic Analysis off) so
   coverage is reported, then handle what the first CI analysis finds. Not working yet
   (2026-10-28): on PRs #7 and #8 the `sonarqube` job skipped with "The SONAR_TOKEN secret is
   not set", and Automatic Analysis still ran (gate OK; PR #7's only issue, S8786 in `nestjs.ts`,
   fixed in #8, which has 0 issues). The user must add `SONAR_TOKEN` as a repository secret
   (Settings > Secrets and variables > Actions > Repository secrets, not a variable or an
   environment secret) and turn Automatic Analysis off in SonarCloud.
2. Answer quality of llama3.2:3b: it embellishes details (in "since when?" answers it invented
   milestones until it was restricted to the oldest excerpt; "NestJS 12 interceptors are global by
   default" in a normal answer). A stronger free hosted model (Groq, OpenAI-compatible provider
   already supported) would also remove the cold start; the user's call (API key, external service).
3. Cold-start latency on the VPS: 182 s to the first token. (Node's 300 s limit on response headers
   is gone with the Rust client, which waits as long as the browser does.) Options: keeping the model
   loaded (`keep_alive`, ~2 GB of RAM on a box shared with the mail server: the user's call); a
   smaller/faster model.
4. Exact-identifier misses (`req.params`, `useSeoMeta`): a cheap identifier match on top of
   vector search, without bringing back the reranker; measure with the evals. The "since when?"
   search already does a literal match for API names; the same idea could serve here.
5. Halve the embeddings on disk with pgvector's `halfvec(384)`: a migration, to measure with the evals.
6. Index migration guides kept in separate repos (Vue 3) for "what replaced X" questions.
7. Keep the production index fresh: `reingest.yml` can't reach the prod Postgres (bound to the
   VPS's localhost), so new releases need the local ingest + dump/restore below; decide whether
   to automate it.
8. More frameworks (SvelteKit, React Router/Remix, Astro, Fastify) and golden retrieval questions
   for the old versions (React 0.x–16.x, Node 0.x, Next.js READMEs, NestJS 4).

## Commands
- Postgres: `npm run db:up`, then `npm run db:migrate`
- Ingest: `npm run ingest:vue` (or `npm run ingestion -- <command>`), status:
  `npm run ingestion -- status`
- Run web + api: `npm start` (= `npx nx run-many -t serve -p web api`)
- Full stack in Docker: `docker compose up -d --build`
- Tests: `npm test`; integration: `npm run test:integration` (needs `npm run db:up`);
  browser E2E: `npm run e2e`; API E2E: `npx nx e2e api-e2e`; evals: `npm run eval`
- Coverage: `npm run test:coverage` (SonarQube Cloud scans from CI only)
- Refresh the production index (schemas must match): ingest locally (`rebuild <fw>` for older
  versions), check `npm run eval -- --assert`, then
  `docker exec semver-sage-postgres-1 pg_dump -U sage -d semver_sage -Fc --data-only -t doc_versions -t chunks -t chunks_id_seq -f /tmp/data.dump`,
  `docker cp` it out, `scp` it to `ovh-vps`, back up prod the same way, and replace in one
  transaction (~20 s, queries wait on the lock meanwhile; a failure rolls back):
  `{ echo 'BEGIN;'; echo 'TRUNCATE chunks, doc_versions;'; docker exec -i semver-sage-postgres-1 pg_restore --data-only -f - < data.dump; echo 'COMMIT;'; } | docker exec -i semver-sage-postgres-1 psql -U sage -d semver_sage -q -v ON_ERROR_STOP=1`.
  No API restart needed: versions are read live.
- Sign-in deployment (once, after synapse-auth is live with the `semver-sage` client): add
  `PUBLIC_URL=https://semversage.synapseengineering.dev`,
  `OIDC_ISSUER=https://auth.synapseengineering.dev/oidc` and `OIDC_CLIENT_SECRET` (=
  `SEMVER_SAGE_CLIENT_SECRET` of synapse-auth's `.env`) to `~/semver-sage/.env`; migration 005 needs
  `run --rm migrate`, then `up -d --no-deps app` (both compose files each time).
- Deploy code to prod: never compile Rust there (2 vCPU, 3.7 GB shared with the mail server). On
  `main`, `.github/workflows/images.yml` publishes `ghcr.io/nefrozdev/semver-sage` (`latest` and the
  commit); `APP_IMAGE` in `~/semver-sage/.env` names the one to run. On `ovh-vps`, `git pull`, then
  with both files (`docker compose -f docker-compose.yml -f docker-compose.mailcow.yml`, or the app
  loses its mailcow-network alias used by nginx): `pull app`, `run --rm migrate`,
  `up -d --no-deps app`. To go back: another `APP_IMAGE`, then `up -d --no-deps app`.
- Remote work from this Windows/PowerShell machine: upload scripts with `scp` and run them as files
  (`bash file < /dev/null`); don't pipe into `ssh ... bash -s` (a `docker exec -i` inside swallows
  the rest of the script) and don't inline nested quotes (PowerShell 5.1 mangles `\"`). Run long
  jobs under `nohup` with a log.
- Commits: no Co-Authored-By / AI attribution lines (user preference).

Environment: Windows, Node 24.15 (was 22.15 until 2026-10-27), Rust from `rust-toolchain.toml`
(rustup installs it on the first `cargo`; needs the Visual Studio C++ build tools). GitHub CLI (`gh`) is not installed.
`web:test` failing locally with "Vitest failed to find the runner" (CI green) means
`NX_WORKSPACE_ROOT_PATH` holds a lowercase drive (`c:\Dev\...`, inherited from VS Code): Nx hands
it to Angular's unit-test builder, Node then loads `@vitest/runner` twice (`file:///c:/` and
`file:///C:/`) and the tests get the copy whose runner was never set. Run with
`$env:NX_WORKSPACE_ROOT_PATH = 'C:\Dev\angularapps\semver-sage'` (PowerShell) and all web specs run
locally; do so before every web change instead of relying on CI.
