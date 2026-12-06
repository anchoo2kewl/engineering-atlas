# Turso comparison

Keep redb for immutable captures. Test hybrid search as a separate index. Hybrid returned the expected record for two more questions on a small fixed question set. General search quality remains inconclusive. It found no clear benefit from replacing the current snapshot store.

The implementation is in [experiments/turso](../experiments/turso/README.md). The live portal still uses redb and Tantivy. The candidate makes no model API call and stores no provider key.

## Search result

A fixed private sample had 2,048 records and 18 questions. Six questions used exact terms. Twelve used different words for a known component. Expected records were fixed before the search runs. The same project filter applied to every path. Each question ran five times in rotated order.

| Path | Questions with an expected record in the first five | Mean reciprocal rank at five | Median query time |
|---|---:|---:|---:|
| Current Tantivy text search | 14/18 | 0.622 | 0.072 ms |
| Turso vector search | 15/18 | 0.574 | 3.38 ms |
| Text plus Turso vectors | 16/18 | 0.727 | 3.40 ms |

A higher reciprocal-rank score means that expected records appeared earlier.

The median costs below separate model work from database retrieval. Medians of separate stages do not need to sum to the median end-to-end time.

| Path | Local query embedding | In-process retrieval | End-to-end range |
|---|---:|---:|---:|
| Text | None | 0.048 ms | 0.046–0.138 ms |
| Vectors | 2.808 ms | 0.271 ms | 2.380–6.192 ms |
| Hybrid | 2.785 ms | 0.336 ms | 2.428–6.241 ms |

Query time includes a fresh local query embedding for vector and hybrid search, process communication, retrieval, and JSON decoding. It excludes model startup and index build. Validation of results runs outside the timer. Queries run one at a time against warm indexes. These times do not include HTTP, sign-in, a model answer, or WAN traffic.

All three paths found the expected records for all six exact-term questions. For the twelve paraphrase questions, text found eight, vectors found nine, and hybrid found ten. These are authored component labels, not a blind relevance study. Eighteen questions cannot establish general company-wide answer quality. Vector search alone also placed expected records lower on average than text search.

## Full-capture storage

Both stores saved the same graph with 174,150 records and 534,007 connections. Both retained the original capture and an updated capture. Each path validated and hashed the graph, compressed it with Zstandard level 3, saved revision metadata, and reopened both captures. The update changed the capture title; it did not test incremental graph-row writes.

Five runs per store alternated order. Values below show medians and observed ranges.

| Measure | redb | Turso 0.8.4 |
|---|---:|---:|
| Initial capture write | 4.331 s (4.305–4.407) | 4.437 s (4.328–4.586) |
| Updated capture write | 4.326 s (4.283–4.481) | 4.527 s (4.336–4.594) |
| Peak process resident memory | 2.46 GB (2.462–2.472) | 2.83 GB (2.805–2.830) |
| Logical database file length | 536.9 MB | 467.1 MB |
| Allocated space at process exit | 270.6 MB | 471.2 MB |

A separate CPU profile showed graph validation, JSON serialization for the digest, and Zstandard compression on the write path. The profile run is excluded from all reported timings. These shared costs limit the effect of a database swap.

Both write ranges overlap. Turso had higher median write times in these runs, but the variation does not support a general storage speed claim. Peak memory includes input decode, two writes, and reopen verification. File length can include sparse space. Allocated space includes files such as the WAL. Checkpoint and compaction settings were not normalized, so these artifact sizes do not establish steady-state storage efficiency. Both stores still write whole compressed captures. Neither side in this test implements graph-delta storage.

## Local embeddings and sync

The local embedding model was BAAI/bge-small-en-v1.5, through FastEmbed 0.9.1. It produced 384-dimension vectors and limited each record to 512 model tokens. The raw private evidence retains model file hashes and input hashes.

A separate fixed batch of 64 records ran five times per thread count, in alternating order. One ONNX thread took a median 2.232 seconds (2.219–2.267). Four threads took 0.900 seconds (0.879–0.992). Both produced matching vectors within the checked floating-point tolerance. This is about 2.5 times faster for this batch. It does not establish throughput for the complete corpus.

The content and model-weight cache skipped all 25 unchanged public demo records in a repeat preparation check. Cache preparation rate is separate from actual embedding rate. Turso skipped unchanged document upserts.

Two local collectors wrote distinct synthetic records without a push. Explicit push and pull produced equal records in both replicas. This used the official loopback Turso sync server. It did not test disconnection during transfer, WAN latency, conflicting edits, or cloud availability. Atlas's current redb store has no equivalent collector sync path.

Both stores passed a process-exit recovery check. A committed capture and its current-capture pointer survived. Raw lookup proved that the uncommitted new capture was absent. Both engines may buffer uncommitted writes. This checks publication atomicity, not a torn commit. It does not replace power-loss, disk-failure, or backup restore tests.

## Limits and next decision

The host was a shared 12-core macOS machine. Background load varied. Runs alternated to reduce order bias. Private graphs, questions, raw results, model caches, and profile traces remain outside the public repository. Only this aggregate Markdown report is public; raw metadata can contain local paths and sync diagnostics. There were no failed trials in the reported runs.

The vector candidate uses an exact scan. It has no approximate nearest-neighbor index. It does not remove deleted records or retain vector history by capture. It must not replace the production index as it stands. The measured search benefit comes from embeddings and fusion; it does not prove that Turso is the best vector store.

Before a production search rollout, test a larger independently labeled question set, complete stale-record removal and capture-scoped vector history, and measure concurrent portal requests. Keep current capture backups and recovery paths. A complete storage migration is not supported by these results.
