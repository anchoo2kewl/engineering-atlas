import hashlib
import unittest
from prepare import embed_changed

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
        vectors, changed = embed_changed(model, ["a", "a", "b"], cache, "weights1")
        self.assertEqual((len(vectors), changed, len(model.texts)), (3, 2, 2))
        self.assertEqual(embed_changed(model, ["a", "b"], cache, "weights1")[1], 0)
        self.assertEqual(embed_changed(model, ["a", "new"], cache, "weights1")[1], 1)
        self.assertEqual(embed_changed(model, ["a"], cache, "weights2")[1], 1)
    def test_invalid_cache_is_refused(self):
        key = hashlib.sha256(b"weights\0a").hexdigest()
        with self.assertRaises(ValueError):
            embed_changed(Model(), ["a"], {key: [1.0]}, "weights")

if __name__ == "__main__":
    unittest.main()
