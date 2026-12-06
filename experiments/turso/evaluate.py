"""Frozen relevance and loopback HTTP evaluation; no production routes or provider calls."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import http.client
import json
import os
from pathlib import Path
import random
import statistics
import subprocess
import time
import threading
import urllib.parse

from fastembed import TextEmbedding
from prepare import MODEL

MODES = ["text", "vector", "hybrid", "memory", "hybrid_memory"]

def scores(ids, question):
    expected = set(question["expected"])
    if not expected:
        return {"empty": not ids}
    ranks = [i+1 for i, key in enumerate(ids) if key in expected]
    return {"hit": bool(ranks), "recall": len(ranks)/len(expected),
            "mrr": 1/min(ranks) if ranks else 0.0, "all_required": expected <= set(ids)}

def interval(values):
    return {"median": statistics.median(values), "min": min(values), "max": max(values),
            "p95": sorted(values)[min(len(values)-1, int(len(values)*0.95))]}

def paired_bootstrap(a, b, seed=20261206):
    if len(a) != len(b) or not a:
        raise ValueError("paired samples required")
    rng = random.Random(seed)
    delta = [float(y)-float(x) for x,y in zip(a,b,strict=True)]
    samples = sorted(statistics.mean(rng.choices(delta, k=len(delta))) for _ in range(5000))
    return {"difference": statistics.mean(delta), "lower_95": samples[125], "upper_95": samples[4874],
            "unit": "question", "method": "paired percentile bootstrap; no cluster correction"}

def validate(bundle, questions):
    projects = {n["id"]: n["evidence"]["source"] for n in bundle["graph"]["nodes"]}
    if not questions or len({q["id"] for q in questions}) != len(questions):
        raise ValueError("unique question IDs required")
    for q in questions:
        if not q["question"].strip() or len(q["question"].encode())>2000:
            raise ValueError("invalid question")
        if not isinstance(q.get("project",""),str):
            raise ValueError("project must be a string")
        expected = q["expected"]
        if q["category"] in {"boundary","unanswerable"} and expected:
            raise ValueError("negative questions must have no expected records")
        if q["category"]=="boundary" and (not q.get("project") or q["project"] in set(projects.values())):
            raise ValueError("boundary scope must be a verified missing project")
        if q["category"]=="cross_component" and (len(expected)<2 or not q.get("require_all")):
            raise ValueError("cross-component questions must require multiple records")
        if len(expected) != len(set(expected)) or any(r not in projects for r in expected):
            raise ValueError("invalid expected records")
        if q.get("project") and any(projects[r] != q["project"] for r in expected):
            raise ValueError("expected record outside project")
        if q["category"] not in {"boundary", "unanswerable"} and not expected:
            raise ValueError("answerable question needs expected records")
    return projects

def parity_questions(questions, projects):
    existing=set(projects.values())
    return [q for q in questions if not q.get("project") or q["project"] in existing]

def check_manifest(manifest, bundle_bytes, question_bytes, bundle, questions):
    counts={"records":len(bundle["documents"]),"questions":len(questions),
            "answerable":sum(bool(q["expected"]) for q in questions)}
    if any(manifest[k]!=v for k,v in counts.items()):
        raise ValueError("manifest count mismatch")
    hashes={"bundle_sha256":hashlib.sha256(bundle_bytes).hexdigest(),"questions_sha256":hashlib.sha256(question_bytes).hexdigest()}
    if any(manifest[k]!=v for k,v in hashes.items()):
        raise ValueError("manifest hash mismatch")
    return hashes

def run(binary, bundle_path, question_path, output, rounds, manifest_path):
    bundle_bytes=bundle_path.read_bytes();question_bytes=question_path.read_bytes()
    bundle=json.loads(bundle_bytes);questions=json.loads(question_bytes)
    hashes=check_manifest(json.loads(manifest_path.read_bytes()),bundle_bytes,question_bytes,bundle,questions)
    binary_hash=hashlib.sha256(binary.read_bytes()).hexdigest()
    projects=validate(bundle,questions)
    model=TextEmbedding(model_name=MODEL,threads=4,cache_dir=str(bundle_path.parent/"model"))
    vectors={q["id"]:next(model.embed([q["question"]])).tolist() for q in questions}
    token=os.urandom(32).hex()
    process=subprocess.Popen([str(binary),"evaluate-http",str(bundle_path),str(output/"vectors.db")],
        stdin=subprocess.PIPE,stdout=subprocess.PIPE,text=True)
    process.stdin.write(json.dumps({"token":token})+"\n");process.stdin.flush()
    clients=threading.local()
    def request(url,mode,q,vector,depth=5):
        if not hasattr(clients,"connection"):
            parsed=urllib.parse.urlsplit(url)
            clients.connection=http.client.HTTPConnection(parsed.hostname,parsed.port,timeout=30)
        clients.connection.request("POST","/search",body=json.dumps({"mode":mode,"question":q["question"],
            "project":q.get("project",""),"embedding":vector,"depth":depth}).encode(),
            headers={"Authorization":"Bearer "+token,"Content-Type":"application/json"})
        response=clients.connection.getresponse();body=response.read()
        if response.status!=200:raise RuntimeError(f"evaluation request failed: {response.status}")
        return json.loads(body)
    rows=[]
    try:
        ready=json.loads(process.stdout.readline());url=ready["url"]
        parsed=urllib.parse.urlsplit(url)
        if (not ready["ready"] or parsed.scheme!="http" or parsed.hostname!="127.0.0.1" or parsed.username
            or parsed.path not in {"","/"} or parsed.query or parsed.fragment
            or ready["records"]!=len(projects) or ready["bundle_sha256"]!=hashes["bundle_sha256"]):
            raise RuntimeError("evaluation server input mismatch")
        for headers in [{},{"Authorization":"Bearer "+token,"Origin":"https://outside.example"}]:
            conn=http.client.HTTPConnection("127.0.0.1",parsed.port,timeout=10)
            try:
                conn.request("POST","/search",body=b'{"mode":"text","question":"test"}',headers={"Content-Type":"application/json",**headers})
                response=conn.getresponse();response.read()
                if response.status!=401:raise RuntimeError("evaluation auth boundary failed")
            finally:conn.close()
        def query(mode,q,phase):
            start=time.perf_counter();embedding_ms=0.0
            vector=[]
            if mode!="text":
                vector=next(model.embed([q["question"]])).tolist() if phase=="client_embedding" else vectors[q["id"]]
                embedding_ms=(time.perf_counter()-start)*1000 if phase=="client_embedding" else 0.0
            response=request(url,mode,q,vector);elapsed=(time.perf_counter()-start)*1000
            ids=response["ids"]
            if len(ids)!=len(set(ids)) or any(r not in projects or (q.get("project") and projects[r]!=q["project"]) for r in ids):
                raise RuntimeError("invalid result IDs or project boundary")
            if q["category"]=="boundary" and ids:raise RuntimeError("project boundary leaked records")
            return {"id":q["id"],"mode":mode,"category":q["category"],"ids":ids,"embedding_ms":embedding_ms,
                "retrieval_ms":response["retrieval_ms"],"end_to_end_ms":elapsed,**scores(ids,q)}
        for q in questions:
            for mode in MODES:query(mode,q,"http")
        quality=[query(mode,q,"http") for q in questions for mode in MODES]
        (output/"quality-raw.json").write_text(json.dumps(quality,indent=2))
        parity={}
        nonempty=parity_questions(questions,projects)
        for depth in [5,20]:
            pairs=[(request(url,"vector",q,vectors[q["id"]],depth)["ids"],request(url,"memory",q,vectors[q["id"]],depth)["ids"]) for q in nonempty]
            parity[str(depth)]={"questions":len(pairs),"ordered_equal":sum(a==b for a,b in pairs),"set_equal":sum(set(a)==set(b) for a,b in pairs),
                "mean_jaccard":statistics.mean(len(set(a)&set(b))/len(set(a)|set(b)) if a or b else 1.0 for a,b in pairs),"excluded_empty_scopes":len(questions)-len(nonempty)}
        load_questions=[q for q in questions if q["expected"]]
        for phase in ["http","client_embedding"]:
            for concurrency in [1,8]:
                with ThreadPoolExecutor(max_workers=concurrency) as pool:
                    barrier=threading.Barrier(concurrency)
                    def warm_worker(_):
                        query("hybrid",questions[0],phase);barrier.wait(timeout=30)
                    list(pool.map(warm_worker,range(concurrency)))
                    for iteration in range(rounds):
                        order=MODES[iteration%len(MODES):]+MODES[:iteration%len(MODES)]
                        work=list(load_questions);random.Random(20261206+iteration).shuffle(work)
                        for mode in order:
                            start=time.perf_counter()
                            measured=list(pool.map(lambda q:query(mode,q,phase),work))
                            wall=time.perf_counter()-start
                            rows.append({"phase":phase,"mode":mode,"client_workers":concurrency,"round":iteration,"wall_seconds":wall,
                                "requests":len(measured),"requests_per_second":len(measured)/wall,"queries":measured})
        answerable=[q for q in questions if q["expected"]];summary={}
        lookup={(r["id"],r["mode"]):r for r in quality}
        for mode in MODES:
            positive=[lookup[(q["id"],mode)] for q in answerable]
            groups={category:[r for r in positive if r["category"]==category] for category in sorted({q["category"] for q in answerable})}
            summary[mode]={"hit_at_5":statistics.mean(r["hit"] for r in positive),"recall_at_5":statistics.mean(r["recall"] for r in positive),
                "mrr_at_5":statistics.mean(r["mrr"] for r in positive),"all_required_at_5":statistics.mean(r["all_required"] for r in positive),
                "by_category":{c:{"questions":len(g),"hits":sum(r["hit"] for r in g),"all_required":sum(r["all_required"] for r in g)} for c,g in groups.items()},
                "negative_nonempty":sum(bool(r["ids"]) for r in quality if r["mode"]==mode and r["category"]=="unanswerable"),
                "boundary_nonempty":sum(bool(r["ids"]) for r in quality if r["mode"]==mode and r["category"]=="boundary"),"latency":{}}
            for phase in ["http","client_embedding"]:
                summary[mode]["latency"][phase]={}
                for concurrency in [1,8]:
                    trials=[r for r in rows if r["mode"]==mode and r["client_workers"]==concurrency and r["phase"]==phase]
                    summary[mode]["latency"][phase][str(concurrency)]={"round_median_ms":interval([statistics.median(q["end_to_end_ms"] for q in r["queries"]) for r in trials]),
                        "round_p95_ms":interval([interval([q["end_to_end_ms"] for q in r["queries"]])["p95"] for r in trials]),
                        "requests_per_second":interval([r["requests_per_second"] for r in trials]),
                        "embedding_ms":interval([q["embedding_ms"] for r in trials for q in r["queries"]]),
                        "retrieval_ms":interval([q["retrieval_ms"] for r in trials for q in r["queries"]])}
        paired={mode:paired_bootstrap([lookup[(q["id"],"text")]["hit"] for q in answerable],[lookup[(q["id"],mode)]["hit"] for q in answerable]) for mode in MODES[1:]}
        if hashlib.sha256(binary.read_bytes()).hexdigest()!=binary_hash:raise RuntimeError("binary changed during run")
        report={"documents":len(projects),"answerable_questions":len(answerable),"questions":len(questions),"rounds":rounds,"errors":0,
            "summary":summary,"paired_hit_vs_text":paired,"vector_memory_parity":parity,"inputs_sha256":{"binary":binary_hash,**hashes},
            "machine_cores":os.cpu_count(),"load_at_end":os.getloadavg(),"http_settings":"persistent direct loopback connections; eight reused SQL read connections",
            "load_questions":len(load_questions),
            "concurrency_semantics":"client_workers; http replays vectors, client_embedding also runs inference before each request"}
        (output/"report.json").write_text(json.dumps(report,indent=2));(output/"latency-raw.json").write_text(json.dumps(rows))
        print(json.dumps({k:v for k,v in report.items() if k!="inputs_sha256"},indent=2))
    finally:
        process.terminate()
        try:process.wait(timeout=10)
        except subprocess.TimeoutExpired:process.kill();process.wait()

def main():
    p=argparse.ArgumentParser()
    p.add_argument("binary",type=Path);p.add_argument("bundle",type=Path)
    p.add_argument("questions",type=Path);p.add_argument("output",type=Path)
    p.add_argument("--rounds",type=int,default=5)
    p.add_argument("--manifest",type=Path,required=True)
    args=p.parse_args()
    if args.rounds<5:p.error("use at least five rounds")
    args.output.mkdir(mode=0o700,parents=True,exist_ok=False)
    run(args.binary.resolve(),args.bundle.resolve(),args.questions.resolve(),args.output,args.rounds,args.manifest.resolve())

if __name__=="__main__":
    os.umask(0o077)
    main()
