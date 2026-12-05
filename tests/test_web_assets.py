import hashlib
from pathlib import Path
import re
import unittest


class WebAssetsTest(unittest.TestCase):
    def test_browser_asset_versions_match_the_deployed_content(self):
        web = Path(__file__).parents[1] / 'web'
        for page, names in [('index.html', ['style.css']), ('workspace.html', ['style.css', 'app.js', 'human.js'])]:
            html = (web / page).read_text()
            for name in names:
                match = re.search(r'/assets/' + re.escape(name) + r'\?v=([a-f0-9]{12})"', html)
                self.assertIsNotNone(match, f'{page}: {name} needs a content version')
                expected = hashlib.sha256((web / name).read_bytes()).hexdigest()[:12]
                self.assertEqual(match.group(1), expected, f'{name} changed; update its SHA-256 prefix in {page} before deployment')
