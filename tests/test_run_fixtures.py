"""scripts/run-fixtures.py with a fake ene: what it lets pass and what not."""

from __future__ import annotations

import importlib.util
import io
import json
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[1] / 'scripts' / 'run-fixtures.py'

# Asks the model once and prints its answer; FAKE decides what it does wrong.
FAKE_ENE = '''#!/usr/bin/env python3
import json, os, sys, urllib.request
settings = json.load(open(os.environ["ENE_CONFIG_HOME"] + "/settings.json"))
def ask(provider):
    url = settings["customProviders"][provider]["baseUrl"] + "/chat/completions"
    body = json.dumps({"stream": True, "messages": [{"role": "user", "content": sys.argv[-1]}]}).encode()
    try:
        return urllib.request.urlopen(urllib.request.Request(url, body)).read().decode()
    except urllib.error.HTTPError as error:
        return error.read().decode()
fake = os.environ.get("FAKE", "")
said = ask("one")
if fake == "spends": ask("two")
if fake == "twice": ask("one")
with open("log.txt", "a") as log: log.write("once\\n" * (2 if fake == "writes" else 1))
if fake == "differs": said += os.getcwd(); open("count.txt", "w").write(os.getcwd())
print(json.dumps({"type": "result", "message": "Done" if "Done" in said else said, "usage": {"input_tokens": os.getpid() if fake == "differs" else 1}}))
sys.exit(3 if fake == "fails" else 0)
'''


class RunFixturesTest(unittest.TestCase):
    def setUp(self) -> None:
        spec = importlib.util.spec_from_file_location('run_fixtures', SCRIPT)
        self.runner = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(self.runner)
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.ene = self.root / 'ene'
        self.ene.write_text(FAKE_ENE, encoding='utf-8')
        self.ene.chmod(0o755)

    def run_with(self, fake: str) -> tuple[int, str]:
        fixture = {
            'prompt': 'Say done.', 'model': 'one/m', 'env': {'FAKE': fake},
            'replies': {'one': [{'text': 'Done'}], 'two': [{'text': 'Done'}]},
            'expect': {'requests': {'one': 1}, 'files': {'log.txt': 'once\n'}, 'message': ['Done']},
        }
        (self.root / 'x.json').write_text(json.dumps(fixture), encoding='utf-8')
        out = io.StringIO()
        with redirect_stdout(out):
            code = self.runner.main(['--ene', str(self.ene), '--fixtures', str(self.root)])
        return code, out.getvalue()

    def test_a_good_run_passes(self) -> None:
        code, out = self.run_with('')
        self.assertEqual(code, 0, out)

    def test_each_kind_of_wrong_run_fails(self) -> None:
        for fake, said in [
            ('fails', 'exit: [3]'), ('spends', "'two': 1"), ('twice', 'no scripted reply'),
            ('writes', 'log.txt'), ('differs', 'not the same twice: usage'),
        ]:
            with self.subTest(fake):
                code, out = self.run_with(fake)
                self.assertEqual(code, 1, out)
                self.assertIn(said, out)


if __name__ == '__main__':
    unittest.main()
