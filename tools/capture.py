"""Read-only Git and Graphify capture. Private captures belong outside the source checkout."""
import argparse
import bisect
import datetime
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import stat


def digest(value):
    return hashlib.sha256(value if isinstance(value, bytes) else value.encode()).hexdigest()


def text_limit(value, size):
    return str(value).encode('utf-8')[:size].decode('utf-8', errors='ignore')


def safe_read(root, relative, maximum=4*1024*1024):
    parts=Path(relative).parts
    if not parts or Path(relative).is_absolute() or any(p in ('.','..') for p in parts):
        return None
    fd=os.open(root,os.O_RDONLY|os.O_DIRECTORY)
    try:
        for part in parts[:-1]:
            nxt=os.open(part,os.O_RDONLY|os.O_DIRECTORY|os.O_NOFOLLOW,dir_fd=fd)
            os.close(fd);fd=nxt
        child=os.open(parts[-1],os.O_RDONLY|os.O_NOFOLLOW|os.O_NONBLOCK,dir_fd=fd)
        with os.fdopen(child,'rb') as stream:
            if not stat.S_ISREG(os.fstat(stream.fileno()).st_mode):return None
            data=stream.read(maximum+1)
            return data if len(data)<=maximum else None
    except OSError:
        return None
    finally:
        os.close(fd)


SOURCE_TYPES={'.go','.rs','.py','.js','.jsx','.ts','.tsx','.md','.rst','.adoc','.yaml','.yml','.json','.toml','.sql','.proto','.tf','.sh','.css','.html'}
SECRET_LINE=re.compile(r"(?:sk-[A-Za-z0-9_-]{20,}|gh[pousr]_[A-Za-z0-9_]{25,}|github_pat_[A-Za-z0-9_]{20,}|AIza[A-Za-z0-9_-]{30,}|xox[baprs]-[A-Za-z0-9-]{20,}|AKIA[A-Z0-9]{16}|eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}|(?:password|client_secret|api_key|access_token|refresh_token|aws_secret_access_key|encryption_key|master_key|secret_key|secret|token)\s*[\"']?\s*[:=]\s*[\"'][^\"'\s]{8,}[\"']|[a-z]+://[^\s/:]+:[^\s@]+@)",re.IGNORECASE)


SECRET_ASSIGN=re.compile(r"(?:password|client_secret|api_key|access_token|refresh_token|aws_secret_access_key|encryption_key|master_key|secret_key|secret|token|authorization)\s*[\"']?\s*[:=]",re.IGNORECASE)


def source_chunks(body):
    try:text=body.decode('utf-8')
    except UnicodeDecodeError:return []
    if '\0' in text:return []
    chunks=[];lines=[];start=1;size=0;redactions=0;truncated=0;private_key=False;secret_indent=None
    for number,line in enumerate(text.splitlines(keepends=True),1):
        begin=bool(re.search(r'-----BEGIN .*PRIVATE KEY-----',line))
        end=bool(re.search(r'-----END .*PRIVATE KEY-----',line))
        if begin:private_key=True
        indent=len(line)-len(line.lstrip())
        if secret_indent is not None and line.strip() and indent<=secret_indent:secret_indent=None
        assignment=SECRET_ASSIGN.search(line)
        redacted=private_key or secret_indent is not None or bool(SECRET_LINE.search(line)) or bool(assignment)
        if assignment and re.search(r'[:=]\s*[|>][-+]?\s*$',line):secret_indent=indent
        cut=len(line.encode())>16000 and not redacted
        clean=('[REDACTED: sensitive source line]\n' if redacted else text_limit(line,15999)+'\n' if cut else line)
        if lines and size+len(clean.encode())>16000:
            chunks.append((start,number-1,''.join(lines),redactions,truncated));lines=[];size=0;start=number;redactions=0;truncated=0
        lines.append(clean);size+=len(clean.encode());redactions+=int(redacted);truncated+=int(cut)
        if end:private_key=False
    if lines:chunks.append((start,start+len(lines)-1,''.join(lines),redactions,truncated))
    return chunks


def apply_source_findings(sources, starts, findings):
    blocked={}
    for item in findings:
        for line in range(item['StartLine'],item['EndLine']+1):
            index=bisect.bisect_right(starts,line)-1
            if index>=0:blocked.setdefault(index,set()).add(line-starts[index])
    count=0
    for index,lines in blocked.items():
        node=sources[index];text=node['description'].split('\n')
        for line in lines:
            if 0<=line<len(text) and text[line] and text[line] not in ('[REDACTED: sensitive source line]','[REDACTED: credential scanner finding]'):
                text[line]='[REDACTED: credential scanner finding]';count+=1
                node['properties']['redacted_lines']=node['properties'].get('redacted_lines',0)+1
        node['description']='\n'.join(text)
    return count


def scan_sources(graph):
    sources=[n for n in graph['nodes'] if n['kind']=='source']
    if not sources:return
    scanner=shutil.which('gitleaks')
    if not scanner:
        omitted={n['id'] for n in sources}
        graph['nodes']=[n for n in graph['nodes'] if n['id'] not in omitted]
        graph['edges']=[e for e in graph['edges'] if e['from'] not in omitted and e['to'] not in omitted]
        graph['gaps'].append({'scope':'source excerpts','description':'Source text was omitted because Gitleaks is unavailable. Install Gitleaks before source capture.'})
        return
    with tempfile.TemporaryDirectory(prefix='atlas-source-scan-') as tmp:
        root=Path(tmp);text=root/'source.txt';report=root/'report.json';starts=[];line=1
        fd=os.open(text,os.O_WRONLY|os.O_CREAT|os.O_EXCL,0o600)
        with os.fdopen(fd,'w') as stream:
            for node in sources:
                starts.append(line);stream.write(node['description']+'\n');line+=node['description'].count('\n')+1
        result=subprocess.run([scanner,'dir',str(text),'--no-banner','--redact','--report-format','json','--report-path',str(report)],capture_output=True)
        if result.returncode not in (0,1) or not report.exists():raise RuntimeError('Source credential scan failed; capture was not written')
        findings=json.loads(report.read_text()) or []
        if not isinstance(findings,list) or (result.returncode==1 and not findings):raise RuntimeError('Invalid source scanner report')
        count=apply_source_findings(sources,starts,findings)
        graph['gaps'].append({'scope':'source excerpts','description':f'Gitleaks checked captured source text and redacted {count} additional source lines. A scanner does not prove that all confidential values are absent.'})


def run(args, cwd=None, binary=False):
    return subprocess.check_output(args, cwd=cwd, text=not binary, stderr=subprocess.PIPE)


def capture(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--repo', action='append', required=True, metavar='NAME=PATH')
    parser.add_argument('--output', required=True)
    parser.add_argument('--refresh-graph', action='store_true')
    parser.add_argument('--github', action='store_true', help='Capture all visible GitHub releases and milestones')
    parser.add_argument('--title', default='Product architecture')
    args = parser.parse_args(argv)
    graph = {'schema_version': 1, 'title': args.title, 'captured_at': datetime.datetime.now(datetime.timezone.utc).isoformat(), 'synthetic': False, 'nodes': [], 'edges': [], 'gaps': []}
    ids = set()
    edge_ids = set()

    def node(key, kind, label, description, evidence, basis='extracted', properties=None):
        nid = digest(key)
        if nid not in ids:
            graph['nodes'].append({'id': nid, 'kind': kind, 'label': text_limit(label,1000) or kind, 'description': text_limit(description,32000), 'plane': 'declared', 'basis': basis, 'evidence': evidence, 'properties': properties or {}})
            ids.add(nid)
        return nid

    def edge(src, dst, kind, evidence, basis='extracted'):
        eid = digest(f'{src}:{dst}:{kind}:{evidence["locator"]}')
        if eid not in edge_ids and src in ids and dst in ids:
            graph['edges'].append({'id': eid, 'from': src, 'to': dst, 'kind': kind, 'basis': basis, 'evidence': evidence})
            edge_ids.add(eid)

    for spec in args.repo:
        name, raw_path = spec.split('=', 1)
        root = Path(raw_path).resolve(strict=True)
        revision = run(['git', 'rev-parse', 'HEAD'], root).strip()
        dirty = bool(run(['git', 'status', '--porcelain', '--untracked-files=no'], root).strip())
        ref = revision + (':working-tree' if dirty else '')
        def ev(locator, content=b'', analyzer='git-inventory/1'):
            return {'source': name, 'revision': ('github-api:'+graph['captured_at']) if analyzer=='github/api' else ref, 'locator': locator, 'digest': digest(content), 'analyzer': analyzer}
        project = node(f'{name}:project', 'project', name, 'Git project with a persistent Graphify map.', ev('.', revision), properties={'commit': revision, 'dirty': dirty})
        files = {}
        content_hashes = {}
        tracked = run(['git', 'ls-files', '-z'], root).split('\0')
        excluded = 0
        for relative in tracked:
            if not relative:
                continue
            path = root / relative
            parts = Path(relative).parts
            if path.is_symlink() or any(p in ['.git', 'graphify-out', 'node_modules', 'vendor', 'target', 'private'] for p in parts) or re.search(r'(^|/)(\.env($|\.)|id_(rsa|ed25519)|.*\.(pem|key|p12|redb)$)', relative):
                excluded += 1
                continue
            if not path.is_file() or path.stat().st_size > 4 * 1024 * 1024:
                excluded += 1
                continue
            body = safe_read(root,relative)
            if body is None:
                excluded += 1
                continue
            content_hashes[relative] = digest(body)
            kind = 'file'
            base = path.name.lower()
            if base in ['cargo.toml', 'package.json', 'go.mod', 'pyproject.toml', 'docker-compose.yml', 'docker-compose.yaml', 'dockerfile']:
                kind = 'manifest'
            elif path.suffix.lower() in ['.md', '.rst', '.adoc']:
                kind = 'document'
            elif path.suffix.lower() in ['.sql', '.proto'] or 'openapi' in base or 'asyncapi' in base:
                kind = 'contract'
            elif path.suffix.lower() == '.tf' or 'deploy' in parts or 'k8s' in parts:
                kind = 'configuration'
            elif 'test' in base or 'tests' in parts:
                kind = 'test'
            description = relative
            if kind == 'document':
                text = body.decode('utf-8', errors='replace')
                description = '\n'.join(line for line in text.splitlines() if line.startswith('#'))[:8000] or relative
            evidence = ev(relative, body)
            fid = node(f'{name}:file:{relative}', kind, relative, description, evidence, properties={'path': relative, 'bytes': len(body), 'extension': path.suffix.lower()})
            files[relative] = fid
            edge(project, fid, 'contains', evidence)
            if path.suffix.lower() in SOURCE_TYPES or base in ['dockerfile','go.mod','makefile','codeowners']:
                for first,last,text,redactions,truncated in source_chunks(body):
                    source_evidence=ev(f'{relative}#L{first}-L{last}',body,'source-excerpt/1')
                    sid=node(f'{name}:source:{relative}:{first}', 'source', f'{relative}:L{first}-L{last}', text, source_evidence, properties={'file':relative,'line_start':first,'line_end':last,'redacted_lines':redactions,'truncated_lines':truncated})
                    edge(fid,sid,'contains',source_evidence)

        graph['gaps'].append({'scope': name, 'description': f'Inventory excludes {excluded} sensitive, generated, symlink, missing, or oversized paths. Bounded source excerpts retain line citations and redact recognized credential patterns; evidence hashes identify the original files.'})
        if dirty:
            graph['gaps'].append({'scope': name, 'description': 'The working tree differs from HEAD. File evidence describes the working tree, not a deployed artifact.'})
        if args.refresh_graph:
            tool = shutil.which('graphify')
            if not tool:
                raise RuntimeError('Graphify is required for --refresh-graph')
            completed = subprocess.run([tool, 'update', '.'], cwd=root, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
            if completed.returncode:
                raise RuntimeError(f'Graphify failed for {name}: {completed.stdout[-1500:]}')
        gp = root / 'graphify-out/graph.json'
        if gp.exists():
            raw = json.loads(gp.read_text())
            graph_digest = digest(gp.read_bytes())
            graph_commit = raw.get('built_at_commit')
            graph_rev = f'{graph_commit or "unversioned"}:graphify-map'
            if dirty or graph_commit != revision:
                graph['gaps'].append({'scope':name,'description':'Graphify elements were excluded because the map is stale or the working tree is dirty. Refresh a clean project map before import.'})
                raw={'nodes':[],'links':[]}
            mapped = {}
            accepted = []
            for item in raw.get('nodes', []):
                source = item.get('source_file', '')
                if source not in files:
                    continue
                evidence = {'source': name, 'revision': graph_rev, 'locator': f'{source}#{item.get("source_location", "")}', 'digest': content_hashes[source], 'analyzer': 'graphify/ast' if item.get('_origin') == 'ast' else 'graphify/imported'}
                basis = 'extracted' if item.get('_origin') == 'ast' else 'inferred'
                nid = node(f'{name}:graphify:{item["id"]}', 'symbol', item.get('label', item['id']), item.get('description', item.get('community_name', 'Code element')), evidence, basis, {'file': source, 'community': item.get('community_name', ''), 'graphify_id': str(item['id'])})
                mapped[str(item['id'])] = nid
                accepted.append((item, evidence))
                edge(files[source], nid, 'contains', evidence, basis)
                community = str(item.get('community_name') or 'Unclassified code')
                module_evidence = {'source': name, 'revision': graph_rev, 'locator': f'graphify-out/graph.json#community:{digest(community)}', 'digest': graph_digest, 'analyzer': 'graphify/community'}
                module = node(f'{name}:module:{community}', 'module', community, 'Graphify code community. This grouping is inferred and does not establish an architectural boundary.', module_evidence, 'inferred', {'community': community})
                edge(project, module, 'contains', module_evidence, 'inferred')
                edge(module, nid, 'contains', evidence, 'inferred')
            relations = {'calls': 'calls', 'imports': 'depends_on', 'depends_on': 'depends_on', 'reads': 'reads', 'writes': 'writes', 'implements': 'implements'}
            for item in raw.get('links', raw.get('edges', [])):
                src = mapped.get(str(item.get('source')))
                dst = mapped.get(str(item.get('target')))
                if not src or not dst:
                    continue
                source = item.get('source_file', '')
                evidence = {'source': name, 'revision': graph_rev, 'locator': f'{source}#{item.get("source_location", "")}', 'digest': content_hashes.get(source, digest(json.dumps(item, sort_keys=True))), 'analyzer': 'graphify/relations'}
                relation = item.get('relation', 'related')
                edge(src, dst, relations.get(relation, relation), evidence, 'extracted' if item.get('confidence') == 'EXTRACTED' else 'inferred')
            map_id = node(f'{name}:graphify-map', 'map', f'{name} code map', f'Graphify: {len(mapped)} imported code elements. Relations retain source evidence and extraction labels.', ev('graphify-out/graph.json', gp.read_bytes(), 'graphify/import'), properties={'built_at_commit': graph_commit or 'not recorded', 'captured_elements': len(mapped)})
            edge(project, map_id, 'contains', ev('graphify-out/graph.json', gp.read_bytes(), 'graphify/import'))
            if graph_commit != revision:
                graph['gaps'].append({'scope': name, 'description': f'Graphify map records commit {graph_commit or "unknown"}; project HEAD is {revision}. Treat the map as a separate evidence version.'})
        else:
            graph['gaps'].append({'scope': name, 'description': 'Graphify map is unavailable. Run capture with --refresh-graph before relying on code relationship coverage.'})
        # Git history is complete to the extent of the local clone. Do not call commits production releases.
        history = run(['git', 'log', 'HEAD', '--format=%H%x00%aI%x00%s%x00%b%x1e'], root)
        commits = {}
        for line in history.split('\x1e'):
            line = line.strip()
            fields = line.split('\0', 3)
            if len(fields) != 4:
                continue
            sha, date, subject, body = fields
            merged = subject.startswith('Merge pull request #')
            label = body.strip().split('\n')[0] if merged and body.strip() else subject
            properties = {'date': date, 'commit': sha}
            if merged: properties['release_type'] = 'merged_change'
            cid = node(f'{name}:commit:{sha}', 'milestone' if merged else 'commit', label, (subject+'\n'+body).strip(), ev(f'git:{sha}', line), properties=properties)
            if merged: edge(project, cid, 'merged_change', ev(f'git:{sha}', line))
            commits[sha] = cid
        tags = run(['git', 'for-each-ref', '--format=%(refname:strip=2)%00%(objectname)%00%(*objectname)%00%(creatordate:iso-strict)', 'refs/tags'], root).splitlines()
        for tag_row in tags:
            tag,object_id,peeled,date=tag_row.split('\0',3)
            sha=peeled or object_id
            release = node(f'{name}:tag:{tag}', 'release', tag, 'Git tag. Production deployment is not implied.', ev(f'git-tag:{tag}', sha), properties={'date': date, 'commit': sha, 'release_type': 'git_tag'})
            edge(project, release, 'released', ev(f'git-tag:{tag}', sha))
            if sha in commits:
                edge(release, commits[sha], 'points_to', ev(f'git-tag:{tag}', sha))
        shallow = run(['git', 'rev-parse', '--is-shallow-repository'], root).strip() == 'true'
        graph['gaps'].append({'scope': name, 'description': f'History: {len(commits)} locally available commits, {len(tags)} Git tags. Shallow clone: {shallow}. Commits and tags do not prove production deployment.'})
        if args.github:
            remote = run(['git', 'remote', 'get-url', 'origin'], root).strip()
            match = re.search(r'github\.com[:/]([^/]+/[^/]+?)(?:\.git)?$', remote)
            if not match:
                raise RuntimeError(f'Cannot identify GitHub source for {name}')
            repo = match.group(1)
            for endpoint, kind in [('releases?per_page=100', 'release'), ('milestones?state=all&per_page=100', 'milestone')]:
                pages = json.loads(run(['gh', 'api', '--paginate', '--slurp', f'repos/{repo}/{endpoint}']))
                rows = [row for page in pages for row in page]
                for row in rows:
                    locator = row['html_url']
                    properties = {'date': row.get('published_at') or row.get('closed_at') or row.get('created_at', ''), 'url': locator, 'state': row.get('state', 'draft' if row.get('draft') else 'published'), 'release_type': 'github', 'tag': row.get('tag_name', ''), 'number': row.get('number'), 'open_issues': row.get('open_issues'), 'closed_issues': row.get('closed_issues')}
                    rid = node(f'{name}:github:{kind}:{row["id"]}', kind, row.get('title') or row.get('name') or row.get('tag_name'), row.get('body') or row.get('description') or '', ev(locator, json.dumps(row, sort_keys=True), 'github/api'), properties=properties)
                    edge(project, rid, 'released' if kind == 'release' else 'planned', ev(locator, str(row['id']), 'github/api'))
                print(f'{name}: {len(rows)} GitHub {kind} records', file=sys.stderr)
        for relative,expected in content_hashes.items():
            body=safe_read(root,relative)
            if body is None or digest(body)!=expected:
                raise RuntimeError(f'Source changed during capture: {name}/{relative}')
        if run(['git','rev-parse','HEAD'],root).strip()!=revision:
            raise RuntimeError(f'Source revision changed during capture: {name}')
        print(f'{name}: {len(files)} files, {len(commits)} commits, {len(tags)} tags', file=sys.stderr)
    graph['gaps'].append({'scope': 'product', 'description': 'Code maps show extracted and inferred relations. Product capabilities, runtime coverage, and deployment truth require separate evidence. Scenario impact is a bounded prediction, not execution or a causal guarantee.'})
    scan_sources(graph)
    graph['nodes'].sort(key=lambda n: (n['kind'] != 'project', n['evidence']['source'], n['kind'], n['label'], n['id']))
    graph['edges'].sort(key=lambda e: e['id'])
    out = Path(args.output)
    out.parent.mkdir(parents=True, exist_ok=True)
    fd,tmp_name=tempfile.mkstemp(prefix='.atlas-capture-',dir=out.parent)
    try:
        with os.fdopen(fd,'w') as stream:
            json.dump(graph,stream,separators=(',',':'))
        Path(tmp_name).replace(out)
    finally:
        Path(tmp_name).unlink(missing_ok=True)
    print(f'Captured {len(graph["nodes"])} nodes and {len(graph["edges"])} edges to {out}', file=sys.stderr)


if __name__ == '__main__':
    capture()
