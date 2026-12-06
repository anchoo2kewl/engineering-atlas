# Turso comparison

This package is an isolated Rust candidate. It does not change the portal, its database, its sign-in rules, or its API.

It compares the current redb snapshot store with Turso 0.8.4. Both stores validate the same graph, compute its digest, compress it with Zstandard level 3, and save an immutable capture. The storage command also saves a second capture with a changed title. Both captures must reload with the expected digest. This measures whole-capture writes, not a row-by-row graph migration.

The search candidate stores record metadata and 384-dimension vectors in Turso. It compares existing Tantivy text search, exact Turso cosine search, and reciprocal-rank fusion of both lists. Each path searches the same frozen records. Project filters apply before vector ranking. The embedding model runs locally. No provider key or model API is used. The model truncates each record at 512 tokens.

The embedding cache uses the text hash and ONNX weight hash. It skips unchanged records. It reports cache preparation separately from actual model work. ONNX uses four CPU threads and batches of 64 by default. Turso upserts skip unchanged record bodies. The candidate does not yet remove deleted records or preserve vector history per capture. It must not replace the production index as it stands.

## Run locally

Use Python 3.13 or another version supported by the pinned FastEmbed package. Keep real company captures and results outside this repository.

```sh
cargo test --manifest-path experiments/turso/Cargo.toml --locked
cargo build --release --manifest-path experiments/turso/Cargo.toml --locked
python3.13 -m venv /tmp/atlas-turso-python
/tmp/atlas-turso-python/bin/pip install -r experiments/turso/requirements.txt
/tmp/atlas-turso-python/bin/python -m unittest discover -s experiments/turso -p 'test_*.py'
/tmp/atlas-turso-python/bin/python experiments/turso/prepare.py examples/demo.json /tmp/atlas-turso-input
/tmp/atlas-turso-python/bin/python experiments/turso/compare.py \
  experiments/turso/target/release/atlas-turso-experiment /tmp/atlas-turso-results \
  --graph examples/demo.json --bundle /tmp/atlas-turso-input/bundle.json \
  --queries experiments/turso/queries.json
```

Run the comparison on macOS. The script uses `/usr/bin/time -l` for peak resident memory in bytes. It alternates storage order over five rounds. It rotates search order over five rounds and warms each search path. Every timed vector and hybrid query computes a new local query embedding. End-to-end query time includes embedding, local process communication, retrieval, and result decoding. It excludes model load and index build. Retrieval time alone excludes embedding and process communication. Concurrency is one.

The output reports median, minimum, maximum, error count, hit rate at five results, and mean reciprocal rank. Quality labels are authored expected-record sets, not a blind human relevance study. A hit means that at least one expected record occurs in the first five results. Do not infer company-wide answer accuracy from this measure. The public fixture has only 25 records; use a representative private sample before a storage decision.

## Sync and recovery

Install the official Turso 0.8.4 CLI and verify its release checksum. Start a loopback sync server with synthetic data:

```sh
tursodb /tmp/atlas-sync-server.db --sync-server 127.0.0.1:18479
experiments/turso/target/release/atlas-turso-experiment sync \
  http://127.0.0.1:18479 /tmp/atlas-sync-clients
```

The sync check writes two distinct records locally, pushes both replicas, pulls both, and verifies equal contents. It does not test WAN latency, conflicting edits to the same record, or production cloud availability. The local server has no authentication. Bind it to loopback only.

The crash command commits a baseline capture, then exits with code 17 between capture writes and commit. Recovery must preserve that baseline and its current-capture pointer. It must find no partial new capture:

```sh
experiments/turso/target/release/atlas-turso-experiment crash turso /tmp/atlas-crash.db
experiments/turso/target/release/atlas-turso-experiment recover turso /tmp/atlas-crash.db
# Repeat with redb and a separate database path.
```

This is a process-exit check. It is not a power-loss or disk-failure test. Keep production backup and restore checks in place.

Sources: [Turso Rust SDK](https://docs.turso.tech/sdk/rust/quickstart), [vector search](https://docs.turso.tech/guides/vector-search), [local sync server](https://docs.turso.tech/sync/local-sync-server).

## Held-out HTTP evaluation

The [larger evaluation](../../docs/HYBRID_EVALUATION.md) uses a separate question author and compares text, Turso vectors, in-memory vectors, and both fixed hybrid paths. It separates precomputed-vector HTTP tests from fresh-embedding client tests. Each phase uses one and eight warmed client workers over five rounds.

Use the existing embedding bundle format. The question fixture is a JSON list with unique `id`, `question`, `project`, `category`, `expected`, `rationale`, and `require_all` fields. Categories are `exact`, `paraphrase`, `cross_component`, `release`, `unanswerable`, and `boundary`. Cross-component cases must require at least two records. Negative cases have no expected records. Boundary cases must name a missing project.

Freeze a manifest before testing. It contains `records`, `questions`, `answerable`, `bundle_sha256`, and `questions_sha256`. The SHA-256 fields identify the exact input bytes. Keep the manifest, questions, bundle, and raw outputs outside this repository.

```sh
/tmp/atlas-turso-python/bin/python experiments/turso/evaluate.py \
  experiments/turso/target/release/atlas-turso-experiment \
  /private/path/bundle.json /private/path/questions.json /private/path/results \
  --manifest /private/path/manifest.json
```

The server binds to a random loopback port. The parent passes a fresh token through stdin. Direct HTTP connections bypass proxy settings. The token is not a model key and is never written to the report. All results are read-only. The server stops when the evaluation exits.
