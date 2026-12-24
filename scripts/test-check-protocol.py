#!/usr/bin/env python3
"""Exercise Interrupt validation with a local checkout of the pinned schemas."""
import argparse
import json
import pathlib
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--upstream', type=pathlib.Path, required=True)
args = parser.parse_args()


class InterruptValidationTest(unittest.TestCase):
    def check_capture(self, remove_turn=False):
        fixture = ROOT / 'tests/fixtures/cli-0.160.0.jsonl'
        captures = [json.loads(line) for line in fixture.read_text().splitlines()]
        interrupts = [value for value in captures if value['hook_event_name'] == 'Interrupt']
        self.assertEqual(len(interrupts), 1)
        value = interrupts[0]
        if remove_turn:
            del value['turn_id']
        # Test a derived copy without changing the real sanitized capture.
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            (root / 'scripts').mkdir()
            (root / 'tests/fixtures').mkdir(parents=True)
            checker = root / 'scripts/check-protocol.py'
            shutil.copyfile(ROOT / 'scripts/check-protocol.py', checker)
            (root / 'tests/fixtures/interrupt.jsonl').write_text(json.dumps(value) + '\n')
            return subprocess.run(
                [sys.executable, str(checker), '--upstream', str(args.upstream.resolve())],
                capture_output=True, text=True,
            )

    def test_interrupt_capture_is_counted(self):
        result = self.check_capture()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('Validated 1 captured hook inputs', result.stdout)

    def test_interrupt_missing_turn_is_rejected(self):
        result = self.check_capture(remove_turn=True)
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn("'turn_id' is a required property", result.stderr)


if __name__ == '__main__':
    unittest.main(argv=[sys.argv[0]])
