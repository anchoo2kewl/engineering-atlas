"""Build a fixed sample and local embeddings. No source text leaves this process."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import time

from fastembed import TextEmbedding

MODEL = "BAAI/bge-small-en-v1.5"

def embed_changed(model, texts, cache, signature):
    keys = [hashlib.sha256((signature + "\0" + text).encode()).hexdigest() for text in texts]
    hits = sum(key in cache for key in keys)
    missing = dict.fromkeys(key for key in keys if key not in cache)
    text_by_key = dict(zip(keys, texts, strict=True))
    missing = sorted(missing, key=lambda key: len(text_by_key[key]))
    if missing:
        for key, vector in zip(missing, model.embed([text_by_key[k] for k in missing], batch_size=64), strict=True):
            cache[key] = vector.tolist()
    vectors = [cache[key] for key in keys]
    if any(len(v) != 384 for v in vectors):
        raise ValueError("invalid cached embedding")
    return vectors, len(missing), hits

def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("graph", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--limit", type=int, default=2048)
    parser.add_argument("--threads", type=int, default=4)
    args = parser.parse_args()
    if not 25 <= args.limit <= 500000 or not 1 <= args.threads <= 32:
        parser.error("limit must be 25..500000 and threads 1..32")
    args.output.mkdir(mode=0o700, parents=True, exist_ok=True)
    graph = json.loads(args.graph.read_text())
    # Preserve architecture guides and projects; fill with a stable cross-project sample.
    ranked = sorted(graph["nodes"], key=lambda n: (
        n["kind"] not in {"project", "guide", "service", "data", "component"},
        hashlib.sha256(n["id"].encode()).hexdigest()))[:args.limit]
    selected = {n["id"] for n in ranked}
    sample = dict(graph, nodes=ranked, edges=[e for e in graph["edges"]
                  if e["from"] in selected and e["to"] in selected])
    texts = [f'{n["label"]} {n["kind"]} {n["description"]} {n["evidence"]["locator"]}' for n in ranked]
    model = TextEmbedding(model_name=MODEL, threads=args.threads, cache_dir=str(args.output / "model"))
    signature = hashlib.sha256(b"".join(
        p.read_bytes() for p in sorted((args.output / "model").rglob("*.onnx")))).hexdigest()
    cache_path = args.output / "vectors-cache.json"
    cache = json.loads(cache_path.read_text()) if cache_path.exists() else {}
    start = time.perf_counter()
    vectors, changed, hits = embed_changed(model, texts, cache, signature)
    elapsed = time.perf_counter() - start
    cache_path.write_text(json.dumps(cache)); cache_path.chmod(0o600)
    bundle = {"graph": sample, "documents": [{"node": n, "embedding": v}
              for n, v in zip(ranked, vectors, strict=True)]}
    path = args.output / "bundle.json"
    path.write_text(json.dumps(bundle)); path.chmod(0o600)
    metadata = {"model": MODEL, "dimensions": 384, "threads": args.threads,
        "documents": len(ranked), "embed_seconds": elapsed,
        "prepared_documents_per_second": len(ranked)/elapsed, "unique_embeddings_per_second": changed/elapsed, "embedded_documents": changed, "cache_hits": hits, "deduplicated_documents": len(ranked)-hits-changed,
        "graph_sha256": hashlib.sha256(args.graph.read_bytes()).hexdigest(),
        "bundle_sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
        "embedding_cache": "content and ONNX weight hash; model download excluded",
        "input_limit": "512 model tokens per record",
        "parallelism": "four ONNX CPU threads by default; batches of 64",
        "model_files": {str(p.relative_to(args.output / "model")): hashlib.sha256(p.read_bytes()).hexdigest()
                        for p in (args.output / "model").rglob("*") if p.is_file() and not p.is_symlink()}}
    (args.output / "embedding.json").write_text(json.dumps(metadata, indent=2))
    print(json.dumps({k:v for k,v in metadata.items() if k != "model_files"}))

if __name__ == "__main__":
    os.umask(0o077)
    main()
