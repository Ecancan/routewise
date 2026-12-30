"""Offline checks for the installed-client merge instructions."""
import ast
import json
from pathlib import Path
import unittest

ROOT = Path(__file__).resolve().parent.parent


class Auto(unittest.TestCase):
    def test_hermes(self):
        source = (ROOT / 'integrations/hermes/routewise/__init__.py').read_text()
        profile, = (node for node in ast.walk(ast.parse(source))
                    if isinstance(node, ast.Call) and isinstance(node.func, ast.Name)
                    and node.func.id == 'ProviderProfile')
        fields = {k.arg: ast.literal_eval(k.value) for k in profile.keywords}
        self.assertEqual(fields['fallback_models'], ('auto',))
        self.assertTrue(fields.get('supports_vision'))
        auto = fields['model_capabilities']['auto']
        self.assertTrue(auto['supports_vision'] and auto['supports_tools'])
        self.assertEqual(auto['context_window'], 100000)

    def test_opencode_merge(self):
        fragment = json.loads((ROOT / 'integrations/opencode/provider.json').read_text())
        model = {'name': 'Custom', 'limit': {'context': 100000}}
        delta = fragment['provider']['routewise']['models']['auto']
        model.update({key: delta[key] for key in ('attachment', 'tool_call', 'modalities')})
        self.assertEqual(model['limit'], {'context': 100000})
        self.assertEqual(model['name'], 'Custom')
        self.assertTrue(model['attachment'] and model['tool_call'])
        self.assertEqual(model['modalities']['input'], ['text', 'image'])
        self.assertEqual(model['modalities']['output'], ['text'])


if __name__ == '__main__':
    unittest.main()
