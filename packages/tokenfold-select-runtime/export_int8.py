"""Build the optional pinned Select encoder from a verified local CPU bundle."""
import argparse
import os
from pathlib import Path
from tempfile import TemporaryDirectory


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--bundle', type=Path, required=True)
    parser.add_argument('--manifest-sha256', required=True)
    args = parser.parse_args()
    os.environ.update(HF_HUB_OFFLINE='1', TRANSFORMERS_OFFLINE='1',
                      HF_HUB_DISABLE_TELEMETRY='1', CUDA_VISIBLE_DEVICES='')
    from tokenfold_select_runtime.ettin import EttinDevelopmentScorer, INT8_REVISION, verify_encoder, verified_head

    scorer = EttinDevelopmentScorer(args.bundle, args.manifest_sha256, development=True,
                                    device='cpu', precision='fp32')
    if scorer.revision != INT8_REVISION:
        raise ValueError('int8_encoder_revision_mismatch')
    target = scorer.root / 'encoder.int8.onnx'
    head = scorer.root / 'head.safetensors'
    if not head.exists():
        from safetensors.torch import load_file, save_file
        weights = load_file(scorer.root / 'model.safetensors')
        with TemporaryDirectory(dir=scorer.root) as tmp:
            output = Path(tmp) / head.name
            save_file({k:v for k,v in weights.items() if k.startswith('head.')}, output)
            verified_head(output.parent)
            os.link(output, head)
        del weights
    verified_head(scorer.root)
    if target.exists():
        verify_encoder(scorer.root)
        return
    scorer._load()
    import torch
    from onnxruntime.quantization import QuantType, quantize_dynamic

    class Encoder(torch.nn.Module):
        def __init__(self):
            super().__init__()
            self.encoder = scorer._model.encoder

        def forward(self, ids):
            return self.encoder(input_ids=ids, attention_mask=torch.ones_like(ids)).last_hidden_state[0]

    with TemporaryDirectory(dir=scorer.root) as tmp, torch.inference_mode():
        source = Path(tmp) / 'encoder.onnx'
        output = Path(tmp) / target.name
        torch.onnx.export(Encoder().eval(), (torch.ones((1, 128), dtype=torch.long),),
                          str(source), opset_version=18, dynamo=False, input_names=['ids'],
                          dynamic_axes={'ids': {1: 'L'}})
        quantize_dynamic(str(source), str(output), weight_type=QuantType.QInt8,
                         op_types_to_quantize=['MatMul'])
        verify_encoder(output.parent)
        os.link(output, target)


if __name__ == '__main__':
    main()
