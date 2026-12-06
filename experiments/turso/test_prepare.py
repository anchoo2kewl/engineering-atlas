import hashlib
import unittest
from prepare import embed_changed
from compare import validate_queries

class Vector:
    def tolist(self):
        return [1.0] * 384

class Model:
    def __init__(self):
        self.texts = []
    def embed(self, texts, batch_size):
        self.texts.extend(texts)
        return [Vector() for _ in texts]

class PreparationTests(unittest.TestCase):
    def test_cache_reuses_unchanged_content_and_invalidates_new_weights(self):
        cache, model = {}, Model()
        vectors, changed, hits = embed_changed(model, ["a", "a", "b"], cache, "weights1")
        self.assertEqual(hits, 0)
        self.assertEqual((len(vectors), changed, len(model.texts)), (3, 2, 2))
        self.assertEqual(embed_changed(model, ["a", "b"], cache, "weights1")[1], 0)
        self.assertEqual(embed_changed(model, ["a", "new"], cache, "weights1")[1], 1)
        self.assertEqual(embed_changed(model, ["a"], cache, "weights2")[1], 1)
    def test_quality_labels_must_exist_inside_the_query_project(self):
        data = {"graph": {"nodes": [{"id":"a", "evidence":{"source":"one"}}]}}
        self.assertEqual(validate_queries(data,[{"expected":["a"],"project":"one"}]), {"a"})
        for query in [{"expected":["missing"]}, {"expected":["a"],"project":"two"}, {"expected":[]}]:
            with self.assertRaises(ValueError):
                validate_queries(data,[query])
    def test_invalid_cache_is_refused(self):
        key = hashlib.sha256(b"weights\0a").hexdigest()
        with self.assertRaises(ValueError):
            embed_changed(Model(), ["a"], {key: [1.0]}, "weights")

if __name__ == "__main__":
    unittest.main()
