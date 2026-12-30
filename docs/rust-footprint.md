# What the Rust backend changed

Measured on 2026-12-30, before and after the rewrite: same machine (4 CPUs, Linux), same index (138
versions, 89,710 chunks), same embedding model file.

| | NestJS / Node.js | Rust | |
| --- | --- | --- | --- |
| API memory, model loaded, at rest | 216 MB | 95 MB | -56% |
| API memory after 100 questions | 254 MB | 103 MB | -59% |
| App image, on disk | 1,128 MB | 99 MB | -91% |
| Ingestion image, on disk, without git | 3,100 MB | 171 MB | -94% |
| Ingestion memory, peak (Express docs) | 2,368 MB | 1,183 MB | -50% |
| Time to answer the first request | 0.5 s | 0.03 s | |
| Retrieval, per question (evals) | 13 ms | 16 ms | same range |

What did not change:

- **Answers.** Retrieval scores are the same to the digit (hit@5 95.9%, MRR 0.857, "since when?"
  64/64), because the chunks, embeddings and queries are.
- **The database** (243 MB): same tables, same rows. Storing embeddings as `halfvec` would be the next
  saving there.
- **The time to an answer.** It is spent in the LLM, which also holds far more memory (~2 GB) than the
  API ever did.

## How

- Memory is the resident set (`VmRSS`) of the API process in its container; ranges over three runs
  stayed within 4 MB. "At rest" is 8 s after the start, once the embedding model is loaded. The 100
  questions come from `evals/golden`, four at a time, with a stub in place of the LLM so that only the
  API is measured.
- Image sizes are what `docker image inspect` reports with the containerd image store: compressed
  layers plus unpacked files.
- Ingestion peaks (`VmHWM`) come from indexing the five Express versions into an empty database. Most
  of it is ONNX Runtime embedding 32 texts at once, in both versions.
- Production was not measured: the figures above are not from the VPS.

## Worth knowing

Named prepared statements made the first Rust version's searches seven times slower (145 ms instead of
20): after five runs Postgres switches to a generic plan, which parses the question's vector again for
every row. `create_pool` turns them off, and a test checks it.
