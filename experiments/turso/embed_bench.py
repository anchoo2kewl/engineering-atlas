"""Compare one and four ONNX threads on the same frozen batch."""
import argparse
import json
import os
from pathlib import Path
import statistics
import time

from fastembed import TextEmbedding
import numpy as np
from prepare import MODEL

def main():
    p = argparse.ArgumentParser()
    p.add_argument("bundle", type=Path)
    p.add_argument("output", type=Path)
    args = p.parse_args()
    bundle = json.loads(args.bundle.read_text())
    texts = [f'{n["label"]} {n["kind"]} {n["description"]} {n["evidence"]["locator"]}'
             for n in bundle["graph"]["nodes"][:64]]
    models = {n: TextEmbedding(model_name=MODEL, threads=n, cache_dir=str(args.bundle.parent / "model")) for n in (1, 4)}
    for model in models.values():
        list(model.embed(texts[:1]))
    raw, reference = [], None
    for run in range(5):
        for threads in ([1, 4] if run % 2 == 0 else [4, 1]):
            start = time.perf_counter()
            vectors = np.array(list(models[threads].embed(texts, batch_size=64)))
            seconds = time.perf_counter()-start
            if vectors.shape != (len(texts), 384) or not np.isfinite(vectors).all():
                raise RuntimeError("invalid embeddings")
            if reference is None:
                reference = vectors
            elif not np.allclose(vectors, reference, rtol=1e-4, atol=1e-5):
                raise RuntimeError("parallel results differ")
            raw.append({"run": run, "threads": threads, "seconds": seconds, "documents": len(texts)})
    report = {"errors": 0, "raw": raw, "summary": {}}
    for threads in (1, 4):
        seconds = [r["seconds"] for r in raw if r["threads"]==threads]
        report["summary"][str(threads)] = {"median_seconds": statistics.median(seconds), "min_seconds": min(seconds), "max_seconds": max(seconds), "documents": len(texts)}
    args.output.write_text(json.dumps(report, indent=2)); args.output.chmod(0o600)
    print(json.dumps(report["summary"]))

if __name__ == "__main__":
    os.umask(0o077)
    main()
