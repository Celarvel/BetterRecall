# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
# int8 build of the CNN filter (train_cnn.py, eval_cnn.py; docs\Models\NSFW).
#   <run>\model.onnx -> <run>\model-int8.onnx: static QDQ (activations uint8, weights int8 per channel), MinMax
#   calibration on --calib frames drawn the way training draws them, from the validation sources only (never the
#   held-out set), 20% portrait. The output tail (softmax, top-3 mean) stays float32, so "cells" and "frame" keep the
#   fp32 meaning. QDQ is the portable form: ONNX Runtime CPU, DirectML, the Ryzen AI / Vitis AI and QNN NPU flows,
#   and converters for other runtimes read it.
#   Score it with: eval_cnn.py <run> <eval_root> <today.csv> --skip-export --model model-int8.onnx
# usage: <venv-cu python> -I -X utf8 quant_cnn.py <data_root> <run_dir> [--calib 256] [--v11] [--percentile 99.99]
#   --v11: calibration frames from the 1.1 validation sources (cnn_sources_11.json), image alone at 12% as in training
#   --percentile P: activation ranges from the P-th percentile (first 128 frames) instead of MinMax. MinMax let single outliers
#   stretch the ranges and the 1.1 int8 build lost 12% of fp32's blocks on validation frames; 99.99 loses 3%.
import random, sys
from pathlib import Path
import numpy as np, onnx
from onnxruntime.quantization import CalibrationDataReader, CalibrationMethod, QuantFormat, QuantType, quantize_static
from onnxruntime.quantization.shape_inference import quant_pre_process
sys.path.insert(0, str(Path(__file__).resolve().parent))  # -I drops the script folder from sys.path
import train_cnn as tc

TAIL = {"Softmax", "Slice", "Concat", "Shape", "Reshape", "TopK", "ReduceMean"}


class Frames(CalibrationDataReader):
    def __init__(self, data, n, v11=False):
        src = tc.sources(data, None, data / ("cnn_sources_11.json" if v11 else "cnn_sources.json"), v11)  # cached list, same as training
        rng = random.Random(0); val_idx = set(rng.sample(range(len(src)), len(src) // 20))  # train_cnn's split
        tr = [s for k, s in enumerate(src) if k not in val_idx]; va = [s for k, s in enumerate(src) if k in val_idx]
        bgs = [Path(p) for g, p in src if g == "screen"]; tiles = [p for g, p in tr if tc.CLS[g] == 0 and g != "screen"][:3000]
        tc.bc.init(bgs, tiles); self.ds = tc.Composites(va, bgs, tiles, seed=4242, alone=12 if v11 else 8)
        r = random.Random(7); self.keys = [(r.randrange(len(va)), r.random() < 0.2) for _ in range(n)]; self.i = 0

    def get_next(self):
        if self.i >= len(self.keys): return None
        x = self.ds[self.keys[self.i]][0].numpy().astype(np.float32) / 255; self.i += 1
        if self.i % 32 == 0: print("calib", self.i, flush=True)
        return {"image": x[None]}


def percentile_quant(pre, dst, frames, p, tail):
    """quantize_static keeps every activation of every frame for its histograms (tens of GB here): collect frame by frame instead."""
    from onnxruntime.quantization.calibrate import create_calibrator
    from onnxruntime.quantization.qdq_quantizer import QDQQuantizer
    from onnxruntime.quantization.quant_utils import load_model_with_shape_infer
    from onnxruntime.quantization.registry import QDQRegistry, QLinearOpsRegistry

    class One(CalibrationDataReader):
        def __init__(self, x): self.x = x

        def get_next(self): x, self.x = self.x, None; return x
    ops = list(set(QLinearOpsRegistry) | set(QDQRegistry)); aug = dst.with_name("model-aug.onnx")
    c = create_calibrator(pre, ops, str(aug), CalibrationMethod.Percentile, extra_options={"num_bins": 4096, "percentile": p, "symmetric": False})
    for _ in range(min(128, len(frames.keys))): c.collect_data(One(frames.get_next()))
    q = QDQQuantizer(load_model_with_shape_infer(pre), True, False, QuantType.QInt8, QuantType.QUInt8, c.compute_data(), [], tail, ops,
                     {"ActivationSymmetric": False, "WeightSymmetric": True})
    q.quantize_model(); q.model.save_model_to_file(str(dst)); del c; aug.unlink(missing_ok=True)


def main():
    a = sys.argv[1:]; opt = lambda k, d: type(d)(a[a.index(k) + 1]) if k in a else d
    data, run = Path(a[0]), Path(a[1]); src, pre, dst = run / "model.onnx", run / "model-pre.onnx", run / "model-int8.onnx"
    quant_pre_process(str(src), str(pre), skip_symbolic_shape=True)  # dynamic H/W: symbolic shape inference cannot finish
    m = onnx.load(str(pre)); nodes = list(m.graph.node)
    last = max(i for i, n in enumerate(nodes) if n.op_type == "Conv")  # the 1x1 class conv; everything after is the tail
    tail = [n.name for n in nodes[last + 1:] if n.op_type in TAIL or n.op_type == "Add"]
    print("float tail:", tail, flush=True)
    frames = Frames(data, opt("--calib", 256), "--v11" in a)
    if "--percentile" in a: percentile_quant(pre, dst, frames, opt("--percentile", 99.99), tail)
    else:
        quantize_static(str(pre), str(dst), frames, quant_format=QuantFormat.QDQ,
                        activation_type=QuantType.QUInt8, weight_type=QuantType.QInt8, per_channel=True,
                        calibrate_method=CalibrationMethod.MinMax, nodes_to_exclude=tail,
                        extra_options={"ActivationSymmetric": False, "WeightSymmetric": True})  # no CalibMaxIntermediateOutputs: ORT 1.32 drops the data it flushes; MinMax keeps only per-tensor scalars anyway
    pre.unlink()
    import onnxruntime as ort
    x = np.random.default_rng(0).random((1, 3, 736, 1280), dtype=np.float32)
    f32 = ort.InferenceSession(str(src), providers=["CPUExecutionProvider"]).run(None, {"image": x})[1]
    i8 = ort.InferenceSession(str(dst), providers=["CPUExecutionProvider"]).run(None, {"image": x})[1]
    print("wrote", dst, dst.stat().st_size, "bytes; random-input frame scores fp32", f32.round(4).tolist(), "int8", i8.round(4).tolist())


if __name__ == "__main__":
    main()
