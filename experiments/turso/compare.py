"""Run release-built candidates. Keep inputs and raw output outside the public repo."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import statistics
import subprocess
import time

from fastembed import TextEmbedding
from prepare import MODEL

def stats(values):
    return {"median": statistics.median(values), "min": min(values), "max": max(values), "runs": len(values)}

def run_storage(binary, graph, root, runs):
    results = []
    for i in range(runs):
        for backend in (["redb", "turso"] if i % 2 == 0 else ["turso", "redb"]):
            database = root / f"{backend}-{i}.db"
            start = time.perf_counter()
            proc = subprocess.run(["/usr/bin/time", "-l", str(binary), "storage", backend,
                                   str(graph), str(database)], capture_output=True, text=True, check=True)
            result = json.loads(proc.stdout)
            if not result["verified"]:
                raise RuntimeError("capture validation failed")
            result["process_seconds"] = time.perf_counter()-start
            memory = next(int(line.split()[0]) for line in proc.stderr.splitlines()
                          if "maximum resident set size" in line)
            result["peak_rss_bytes"] = memory  # macOS time -l reports bytes.
            result["database_bytes"] = sum(p.stat().st_size for p in root.glob(database.name + "*") if p.is_file())
            result["allocated_bytes"] = sum(p.stat().st_blocks*512 for p in root.glob(database.name + "*") if p.is_file())
            results.append(result)
            (root / "storage-raw.json").write_text(json.dumps(results, indent=2))
            # Release files after each run. Raw measurements remain available.
            for path in root.glob(database.name + "*"):
                path.unlink()
    summary = {backend: {field: stats([r[field] for r in results if r["backend"] == backend])
               for field in ["setup_ms", "import_ms", "update_ms", "reopen_verify_ms", "process_seconds", "peak_rss_bytes", "database_bytes", "allocated_bytes"]}
               for backend in ["redb", "turso"]}
    (root / "storage.json").write_text(json.dumps(summary, indent=2))
    return summary

def validate_queries(data, queries):
    projects = {n["id"]: n["evidence"]["source"] for n in data["graph"]["nodes"]}
    if not queries or any(not q["expected"] or not set(q["expected"]) <= projects.keys() for q in queries):
        raise ValueError("every expected ID must exist in the frozen sample")
    if any(q.get("project") and any(projects[r] != q["project"] for r in q["expected"]) for q in queries):
        raise ValueError("expected records must belong to the query project")
    return set(projects)

def run_search(binary, bundle, queries_path, root, runs):
    queries = json.loads(queries_path.read_text())
    data = json.loads(bundle.read_text())
    ids = validate_queries(data, queries)
    projects = {n["id"]: n["evidence"]["source"] for n in data["graph"]["nodes"]}
    model = TextEmbedding(model_name=MODEL, threads=4, cache_dir=str(bundle.parent / "model"))
    list(model.embed(["warm up"], batch_size=1))
    process = subprocess.Popen([str(binary), "search", str(bundle), str(root / "vectors.db")],
                               stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, bufsize=1)
    def request(mode, q, embedding):
        process.stdin.write(json.dumps({"mode": mode, "question": q["question"],
                          "project": q.get("project", ""), "embedding": embedding}) + "\n")
        process.stdin.flush()
        line = process.stdout.readline()
        if not line:
            raise RuntimeError(f"search process stopped: {process.poll()}")
        return json.loads(line)
    rows = []
    try:
        ready = json.loads(process.stdout.readline())
        if not ready.get("ready"):
            raise RuntimeError("search process is not ready")
        for q in queries:  # Untimed warm-up for every query and path.
            vector = next(model.embed([q["question"]])).tolist()
            for mode in ["text", "vector", "hybrid"]:
                request(mode, q, vector if mode != "text" else [])
        for i in range(runs):
            for qi, q in enumerate(queries):
                order = ["text", "vector", "hybrid"]
                order = order[i % 3:] + order[:i % 3]
                for mode in order:
                    start = time.perf_counter()
                    vector = next(model.embed([q["question"]])).tolist() if mode != "text" else []
                    embedding_ms = (time.perf_counter()-start)*1000
                    result = request(mode, q, vector)
                    end_to_end_ms = (time.perf_counter()-start)*1000
                    returned = result["ids"]
                    if len(returned) != len(set(returned)) or not set(returned) <= ids:
                        raise RuntimeError("invalid search results")
                    if q.get("project") and any(projects[r] != q["project"] for r in returned):
                        raise RuntimeError("project boundary failed")
                    rank = next((j+1 for j, rid in enumerate(returned) if rid in q["expected"]), None)
                    rows.append({"run": i, "query": qi, "category": q["category"], "mode": mode,
                        "ids": returned, "hit_at_5": rank is not None, "reciprocal_rank": 1/rank if rank else 0,
                        "embedding_ms": embedding_ms, "retrieval_ms": result["retrieval_ms"],
                        "end_to_end_ms": end_to_end_ms})
        # Verify that empty project selection produces no results in vector mode.
        empty = dict(queries[0], project="not-a-project")
        if request("vector", empty, next(model.embed([empty["question"]])).tolist())["ids"]:
            raise RuntimeError("unknown project returned records")
        process.stdin.close()
        code = process.wait(timeout=30)
        if code:
            raise RuntimeError(f"search process failed: {code}")
    except BaseException:
        process.terminate()
        try:
            process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()
        raise
    summary = {}
    for mode in ["text", "vector", "hybrid"]:
        selected = [r for r in rows if r["mode"] == mode]
        summary[mode] = {field: stats([r[field] for r in selected])
            for field in ["embedding_ms", "retrieval_ms", "end_to_end_ms"]}
        summary[mode]["hit_at_5"] = statistics.mean(r["hit_at_5"] for r in selected)
        summary[mode]["mrr_at_5"] = statistics.mean(r["reciprocal_rank"] for r in selected)
        summary[mode]["by_category"] = {cat: statistics.mean(r["hit_at_5"] for r in selected if r["category"]==cat)
                                       for cat in sorted({r["category"] for r in selected})}
    report = {"ready": ready, "documents": len(ids), "questions": len(queries),
              "rounds": runs, "errors": 0, "summary": summary, "raw": rows}
    (root / "search.json").write_text(json.dumps(report, indent=2))
    return {k:v for k,v in report.items() if k != "raw"}

def main():
    p = argparse.ArgumentParser()
    p.add_argument("binary", type=Path)
    p.add_argument("output", type=Path)
    p.add_argument("--graph", type=Path)
    p.add_argument("--bundle", type=Path)
    p.add_argument("--queries", type=Path)
    p.add_argument("--runs", type=int, default=5)
    args = p.parse_args()
    if platform.system() != "Darwin":
        p.error("RSS collection currently requires macOS time -l")
    if bool(args.bundle) != bool(args.queries) or not (args.graph or args.bundle):
        p.error("supply --graph and/or both --bundle and --queries")
    if args.runs < 5:
        p.error("use at least five alternating runs")
    args.output.mkdir(mode=0o700, parents=True, exist_ok=False)
    meta = {"machine": platform.platform(), "cores": os.cpu_count(), "load": os.getloadavg(),
            "concurrency": 1, "query_cache": "warmed; new embedding computed for each vector/hybrid query",
            "binary": str(args.binary.resolve()),
            "binary_sha256": hashlib.sha256(args.binary.read_bytes()).hexdigest(),
            "inputs_sha256": {name: hashlib.sha256(path.read_bytes()).hexdigest()
                              for name,path in [("graph",args.graph),("bundle",args.bundle),("queries",args.queries)] if path}}

    if args.graph:
        meta["storage"] = run_storage(args.binary.resolve(), args.graph.resolve(), args.output, args.runs)
    if args.bundle and args.queries:
        meta["search"] = run_search(args.binary.resolve(), args.bundle.resolve(), args.queries.resolve(), args.output, args.runs)
    (args.output / "report.json").write_text(json.dumps(meta, indent=2))
    print(json.dumps(meta, indent=2))

if __name__ == "__main__":
    os.umask(0o077)
    main()
