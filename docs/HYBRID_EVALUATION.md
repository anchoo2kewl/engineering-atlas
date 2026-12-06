# Held-out hybrid search evaluation

Keep text search as the production default. The larger evaluation did not establish a reliable quality gain from the current hybrid method. Hybrid found a known source for one additional question, but its rank score did not improve. The live portal remains unchanged.

## Quality

A separate source-only author created 60 questions without access to search results or the earlier 18-question set. The fixture cites 42 captured source records. The corpus and questions were frozen before the first search run. The sample contains 8,192 records, four times the earlier sample.

| Method | Known source in first five | Mean reciprocal rank | All required sources in first five |
|---|---:|---:|---:|
| Current text search | 56/60 | 0.760 | 53/60 |
| Exact vector search | 44/60 | 0.556 | 41/60 |
| Text plus vectors | 57/60 | 0.759 | 54/60 |

Turso and the in-memory cosine reference returned identical ordered lists for all 68 nonempty-scope queries at both five and twenty results. Both hybrid methods also had the same quality scores. The observed relevance comes from embeddings and rank fusion, not from the database choice.

| Question type | Count | Text matches | Hybrid matches |
|---|---:|---:|---:|
| Exact names | 16 | 16 | 16 |
| Paraphrases | 24 | 22 | 22 |
| Two-part questions | 8 | 8 | 8 |
| Merged changes | 12 | 10 | 11 |

A match means that at least one expected source appears in the first five results. For two-part questions, both methods retrieved both required records for five of eight questions. A partial match is not a complete answer.

The paired question bootstrap estimates a hybrid hit-rate difference of +1.7 percentage points, with an exploratory 95% interval from −3.3 to +8.3 points. This includes no improvement. The interval does not correct for shared source records or project clusters. It must not support a general relevance claim.

Eight additional questions named systems absent from the capture. All methods still returned nearby records. This measures candidate retrieval, not model answers or hallucinations. A future answer workflow must check whether the evidence supports the requested fact. Four missing-project checks returned no records for every method.

## Query cost

The local HTTP server used a random evaluation token supplied through stdin. It bound only to loopback and refused browser origins. It made no model API call. All methods used identical local BGE-small embeddings and project filters. Vector search used an exact scan. Hybrid used the existing fixed reciprocal-rank fusion rule: constant 60 and twenty candidates per list. No ranking parameter was tuned on the new questions.

The load tests used the 60 answerable questions. Unsupported and missing-project cases stayed outside latency measurements. Five rounds per method ran with one and eight client workers. Mode order rotated. Persistent HTTP connections and the SQL read pool were warmed before timing. Eight SQL connections were leased from the idle pool and returned on errors or cancellation. Correctness checks ran outside query timers.

The first phase replayed precomputed query vectors. It isolates the HTTP retrieval path from embedding inference. Values below are medians of the five round medians.

| Method | One HTTP worker | Eight HTTP workers | Median round p95 with eight workers |
|---|---:|---:|---:|
| Text | 0.30 ms | 0.86 ms | 1.46 ms |
| Turso hybrid | 3.37 ms | 13.69 ms | 55.53 ms |
| In-memory hybrid | 0.98 ms | 2.19 ms | 4.34 ms |

The second phase computed a fresh local query embedding before each vector or hybrid request. Its worker count is client concurrency. It does not guarantee that the same number of HTTP requests are active at once.

| Method | One client worker | Eight client workers |
|---|---:|---:|
| Text | 0.33 ms | 1.25 ms |
| Turso hybrid | 8.29 ms | 28.59 ms |
| In-memory hybrid | 6.31 ms | 19.76 ms |

Across the five HTTP rounds, the one-worker median ranges were 0.290–0.310 ms for text, 3.277–3.689 ms for Turso hybrid, and 0.960–0.985 ms for in-memory hybrid. With eight workers, the ranges were 0.807–0.972 ms, 12.798–18.477 ms, and 2.140–2.405 ms respectively.

All 6,000 measured result lists matched the quality pass, including concurrent fresh inference. These are local query costs, not production capacity measurements. They exclude TLS, SSO, WAN traffic, model startup, and answer generation. The host was a shared 12-core Mac. A diagnostic run with a new SQL connection per request was excluded from these results. A separate profile run is also excluded. That profile showed exact-scan and cosine work in the backend. Client inference was measured separately. These observations do not establish a single production bottleneck.

## Limits and next decision

The fixture was authored by a separate model, not by engineers in a blind relevance study. It contains 19, 19, 18, and four questions across four projects. The last project had only two usable source records in the author pool. Known positive citations are not exhaustive relevance judgments for the full corpus. Returning another useful record can count as a miss here.

The 60 questions, rather than repeated timing rounds, are the quality observations. Private source excerpts, question text, raw ranks, input hashes, model caches, and profile traces remain outside the public repository. The server confirms the hash of the bundle it consumed. A frozen manifest checks counts and hashes before the run. There were no failed measured requests.

The exact scans are reference implementations, not optimized approximate-neighbor indexes. The in-memory reference has no persistence or update-history features. These tests do not rank fully tuned production vector databases. Neither vector path supplies capture-specific history or deleted-record reconciliation. The local token guard does not replace production SSO or company permissions.

The next useful gate is a larger set of engineer-authored questions with independently judged pooled results. Include complete evidence for multi-part questions and unsupported requests. Consider new embedding models on a separate development set before a new held-out test. The present results do not support a production hybrid default or a Turso storage migration.

The reproducible evaluator is [experiments/turso/evaluate.py](../experiments/turso/evaluate.py). It requires a local bundle, question fixture, and frozen manifest. Real company inputs must remain private.
