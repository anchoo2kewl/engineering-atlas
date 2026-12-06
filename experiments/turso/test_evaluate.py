import unittest
import hashlib
import json
from evaluate import paired_bootstrap, scores, validate, check_manifest, parity_questions

class EvaluationTests(unittest.TestCase):
    def test_multi_record_scores_require_both_records(self):
        q={"expected":["a","b"]}
        self.assertEqual(scores(["a","x"],q),{"hit":True,"recall":0.5,"mrr":1.0,"all_required":False})
        self.assertTrue(scores(["b","a"],q)["all_required"])
        self.assertFalse(scores(["x"],q)["hit"])
        self.assertTrue(scores([], {"expected":[]})["empty"])
    def test_bootstrap_pairs_questions_without_counting_repetitions(self):
        self.assertEqual(paired_bootstrap([0,1],[0,1])["difference"],0)
        self.assertEqual(paired_bootstrap([0,0],[1,1])["lower_95"],1)
        with self.assertRaises(ValueError):paired_bootstrap([],[])
    def test_parity_excludes_any_actual_missing_scope(self):
        questions=[{"id":"a","project":"known","category":"unanswerable"},{"id":"b","project":"missing","category":"unanswerable"},{"id":"c","project":"","category":"exact"}]
        self.assertEqual([q["id"] for q in parity_questions(questions,{"node":"known"})],["a","c"])
    def test_manifest_hashes_the_bytes_that_are_consumed(self):
        bundle={"documents":[{}]};questions=[{"expected":["a"]}]
        b=json.dumps(bundle).encode();q=json.dumps(questions).encode()
        manifest={"records":1,"questions":1,"answerable":1,"bundle_sha256":hashlib.sha256(b).hexdigest(),"questions_sha256":hashlib.sha256(q).hexdigest()}
        check_manifest(manifest,b,q,bundle,questions)
        with self.assertRaises(ValueError):check_manifest(dict(manifest,records=2),b,q,bundle,questions)
        with self.assertRaises(ValueError):check_manifest(manifest,b+b" ",q,bundle,questions)
    def test_negative_labels_and_project_boundaries(self):
        bundle={"graph":{"nodes":[{"id":"a","evidence":{"source":"one"}}]}}
        q={"id":"q","question":"What is here?","expected":["a"],"project":"one","category":"exact"}
        validate(bundle,[q])
        with self.assertRaises(ValueError):validate(bundle,[dict(q,project="two")])
        with self.assertRaises(ValueError):validate(bundle,[dict(q,expected=[])])
        validate(bundle,[dict(q,expected=[],category="unanswerable")])
        with self.assertRaises(ValueError):validate(bundle,[dict(q,category="unanswerable")])
        with self.assertRaises(ValueError):validate(bundle,[dict(q,expected=[],category="boundary",project="")])
        with self.assertRaises(ValueError):validate(bundle,[q,q])
        with self.assertRaises(ValueError):validate(bundle,[dict(q,project=None)])

if __name__=="__main__":unittest.main()
