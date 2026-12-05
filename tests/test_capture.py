import importlib.util
import json
from pathlib import Path
import subprocess
import tempfile
import unittest

spec=importlib.util.spec_from_file_location('capture',Path(__file__).parents[1]/'tools/capture.py')
module=importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)

class CaptureTest(unittest.TestCase):
    def test_safe_read_refuses_parent_symlinks_and_utf8_limits(self):
        with tempfile.TemporaryDirectory() as tmp:
            base=Path(tmp);root=base/'repo';root.mkdir();outside=base/'outside';outside.mkdir()
            (outside/'data.md').write_text('# Never import outside content')
            (root/'linked').symlink_to(outside,target_is_directory=True)
            self.assertIsNone(module.safe_read(root,'linked/data.md'))
            self.assertIsNone(module.safe_read(root,'../outside/data.md'))
            self.assertLessEqual(len(module.text_limit('界'*1000,1000).encode()),1000)

    def test_source_excerpts_preserve_lines_and_redact_known_credentials(self):
        body=b'normal line\napi_key="sk-abcdefghijklmnopqrstuvwxyz123456"\n-----BEGIN PRIVATE KEY-----\nprivate material\n-----END PRIVATE KEY-----\nlast line\n'
        chunks=module.source_chunks(body)
        text=''.join(c[2] for c in chunks)
        self.assertNotIn('sk-abcdefghijklmnopqrstuvwxyz',text)
        self.assertNotIn('private material',text)
        self.assertIn('normal line',text)
        self.assertIn('last line',text)
        self.assertEqual(len(text.splitlines()),len(body.splitlines()))
        self.assertEqual(sum(c[3] for c in chunks),4)
        unquoted=module.source_chunks(b'password: hunter2hunter2\napi_key=custom-value-here\nauthorization: Bearer something-private\nsecret: |\n  multi-line-value\nnormal: visible\n')
        clean=''.join(c[2] for c in unquoted)
        for value in ['hunter2hunter2','custom-value-here','something-private','multi-line-value']:self.assertNotIn(value,clean)
        self.assertIn('normal: visible',clean)
        long=module.source_chunks(('界'*20000).encode())
        self.assertEqual(long[0][4],1)
        self.assertLessEqual(len(long[0][2].encode()),16000)

    def test_capture_keeps_source_hashes_and_excludes_secret_paths(self):
        with tempfile.TemporaryDirectory() as tmp:
            root=Path(tmp)/'repo';root.mkdir()
            def git(*args):return subprocess.check_output(['git',*args],cwd=root,stderr=subprocess.DEVNULL,text=True).strip()
            git('init','-b','main')
            (root/'app.py').write_text('def hello():\n    return 1\n')
            (root/'README.md').write_text('# Product\nPrivate prose is not indexed as source text.\n')
            (root/'.env').write_text('SYNTHETIC_SECRET=not-a-real-secret\n')
            git('add','.')
            git('-c','user.name=Test','-c','user.email=test@example.com','commit','-m','Initial test product')
            git('tag','v0.1')
            out=Path(tmp)/'capture.json'
            module.capture(['--repo',f'Example={root}','--output',str(out)])
            graph=json.loads(out.read_text())
            self.assertFalse(graph['synthetic'])
            self.assertTrue(any(n['label']=='v0.1' and n['kind']=='release' for n in graph['nodes']))
            self.assertFalse(any(n['label']=='.env' for n in graph['nodes']))
            doc=next(n for n in graph['nodes'] if n['label']=='README.md')
            self.assertEqual(doc['description'],'# Product')
            ids={n['id'] for n in graph['nodes']}
            self.assertTrue(all(e['from'] in ids and e['to'] in ids for e in graph['edges']))
            self.assertTrue(all(len(n['evidence']['digest'])==64 for n in graph['nodes']))
            self.assertTrue(any('Graphify map is unavailable' in g['description'] for g in graph['gaps']))
            self.assertEqual(out.stat().st_mode & 0o777,0o600)

if __name__=='__main__':unittest.main()
