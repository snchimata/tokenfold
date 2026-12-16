import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

if not sys.flags.isolated:
    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'src'))

from tokenfold_select_runtime import ettin


class Int8Tests(unittest.TestCase):
    def test_int8_requires_pinned_cpu_revision(self):
        with self.assertRaisesRegex(ValueError, 'development_precision'):
            ettin.EttinDevelopmentScorer('.', 'pin', development=True, device='cuda:0', precision='int8-onnx')
        with patch.object(ettin, 'inspect_bundle', return_value={'revision': '0' * 64}):
            with self.assertRaisesRegex(ValueError, 'int8_encoder_revision_mismatch'):
                ettin.EttinDevelopmentScorer('.', 'pin', development=True, device='cpu', precision='int8-onnx')

    def test_int8_rejects_unverified_bytes_before_loading_runtime(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            (root / 'encoder.int8.onnx').write_bytes(b'wrong')
            with self.assertRaisesRegex(ValueError, 'int8_encoder_pin_mismatch'):
                ettin._int8_session(root)

    def test_standalone_head_is_pinned_and_bounded(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            path = root / 'head.safetensors'
            path.write_bytes(b'wrong')
            with self.assertRaisesRegex(ValueError, 'head_pin_mismatch'):
                ettin.verified_head(root)
            path.write_bytes(bytes(2368917))
            with self.assertRaisesRegex(ValueError, 'artifact_byte_limit'):
                ettin.verified_head(root)
