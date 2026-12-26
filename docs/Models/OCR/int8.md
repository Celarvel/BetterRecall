# OCR 1.0: export and int8

How the trained OCR models become ONNX files, and why their int8 files are made after training and not with quantization-aware training. Results of the finished models: [training-record.md](training-record.md).

The first paragraphs name "int8 mixed + QAT" as the plan. It failed. What ships: Lite as variant G (6.3 MB), Medium as plain int8 (19.8 MB).

## Export, precision variants, quantization

**Export pipeline** (on Colab, `export_ocr.sh`):
1. Paddle 3.1.1 CPU export to an inference model. Paddle 3.3.1 does not convert through paddle2onnx 2.1.0.
2. `paddle2onnx`, opset 14, with constant folding.
3. Upgrade to opset 17. INT8 per-channel QDQ needs opset ≥ 13; `rec-main` ships at opset 11.
4. fp16 copy with fp32 inputs and outputs.
5. Parity check against Paddle on 100 crops.

**Dry run** on the lite-s1 checkpoint:
- `rec-fp32.onnx` 21.2 MB and `rec-fp16.onnx` 10.7 MB.
- Both gave identical argmax on 100/100 crops. fp16 probabilities moved by up to 0.19 without changing any decoded character.

**Variants shipped for each OCR model:**
- **fp16.**
- **int8 mixed + QAT**, made in two steps:
  1. Post-training quantization (per-channel QDQ on Conv/MatMul/Gemm), with sensitive layers kept in float by accuracy control.
  2. A short quantization-aware fine-tune.

Measured earlier on T2: plain int8 cost 1.4 points of vi line accuracy (95.35 → 93.98), which is why plain int8 is not shipped.

**Post-training int8 for the v3 finals** (ONNX Runtime static QDQ, per-channel, scored on CPU; line accuracy, %):

| Model, set | fp32 | plain int8 | best mixed (G) |
|---|---|---|---|
| Lite, `val` | 97.67 | 96.93 | 97.30 (−0.37) |
| Lite, `eval-fonts` | 92.65 | 91.25 | 92.10 (−0.55) |
| Lite, `gate-ja` | 94.00 | 91.10 | 92.73 (−1.27) |
| Lite, `bctr-dev` | 24.73 | 22.03 | 23.50 (−1.23) |
| Medium, `eval-fonts` | 93.38 | 91.78 | - |
| Medium, `gate-ja` | 93.56 | 92.34 | - |

- **Weight wrappers:** paddle2onnx wraps every weight in a `Constant` or `Identity` node. The quantizer then treats weights as activations: they stay float and get a runtime QuantizeLinear, so the first "int8" files were as large as fp32. `fold_weights.py` turns them back into initializers first; int8 is then 5.7 MB (Lite) and 19.8 MB (Medium).
- **Mixed precision:**
  - `quant_sensitivity.py` compares every quantized activation with the float model.
  - The weakest are the input image, the means inside the attention blocks and a handful of convolutions.
  - `quant_int8.py` keeps the nodes that produce or read those tensors in float (`QEXCLT`). Variant G keeps 28 nodes in float and is 6.3 MB.
  - Each further layer kept in float buys less: the remaining error is spread across many layers.
- **Calibration:** 650 training-side crops (zh/ja screen, photo text, signboards, vi and Latin replay), never eval sets. Percentile calibration needs fixed-width inputs (`QFIXW`).
- **First verdict:** no post-training variant stays within 0.5 points on every set.
- **Decision (maintainer, 2026-12-04):** Lite variant G is published anyway as `rec-int8.onnx`, labelled as the small, slightly less accurate option. Full table (line accuracy, %, DirectML adapter 1, which is the RTX 3050, not the RX 6600 as first written; DXGI order on this PC is 0 RX 6600, 1 RTX 3050, 2 Intel iGPU. Both cards give identical numbers):

| Set | fp32 | int8 G | Δ |
|---|---|---|---|
| val | 97.67 | 97.30 | −0.37 |
| eval-fonts | 92.65 | 92.10 | −0.55 |
| eval-text | 94.35 | 93.88 | −0.47 |
| gate-en | 97.07 | 96.66 | −0.41 |
| gate-zh | 98.63 | 98.58 | −0.05 |
| gate-ja | 94.00 | 92.73 | −1.27 |
| val3 | 87.11 | 86.48 | −0.63 |
| vintext-dev | 52.10 | 51.23 | −0.87 |
| textocr-val | 54.37 | 51.77 | −2.60 |
| jawild-dev | 49.12 | 47.60 | −1.52 |
| bctr-dev | 24.73 | 23.50 | −1.23 |
| mlt-latin | 78.60 | 78.43 | −0.17 |
| mlt-zh | 36.88 | 35.82 | −1.06 |
| mlt-ja | 46.73 | 45.87 | −0.86 |
| photo-check | 60.43 | 59.15 | −1.28 |

- **Medium (maintainer, 2026-12-04):** plain post-training int8 ships as `rec-int8.onnx` (19.8 MB), labelled faster and less accurate, like Lite's. First sets (fp32 → int8): `val` 97.57 → 97.13 (−0.44), `eval-fonts` 93.38 → 91.65 (−1.73), `eval-text` 95.23 → 93.52 (−1.71), `gate-en` 97.78 → 97.22 (−0.56). The full 15-set table goes on the model card. The app-side upload (`Celarvel/BetterRecall-models`) waits for the maintainer's command.

**Quantization-aware fine-tune (failed, dropped for 0.4.5):**
- **Recipe:**
  - Paddle's built-in `paddle.quantization.QAT` puts fake-int8 quantizers (abs-max, moving average) on every Conv2D and Linear layer. It is switched on by `QAT=1` in `train_l2sp.py`.
  - The fp32 final model is the distillation teacher (KD β 1.0).
  - The data is the v3 mix at LR 1e-5 for one short epoch: Lite about 2,770 steps at batch 48, Medium about 4,000 steps at batch 24.
- **Export:** the trained float weights go through the usual export, then `quant_int8.py` quantizes them again. The weights have learned to tolerate rounding, and the quantized Paddle graph never has to pass through paddle2onnx.
- **Speed and memory:** data loading from a hard disk limits the speed, about 2 s per step with 8 workers. GPU memory peaks at 4.8 GB, after batch 64 had spilled past the 6 GB card.
- **Round 1** (v3 data mix, labels + distillation β 1.0, LR 1e-5): the float weights of the Lite QAT checkpoint already lost 8 points on `gate-ja` (94.00 → 86.00) and 2.8 on `val`. The int8 built from them was worse than post-training G. The photo-heavy v3 mix pulled the 0.3 blend back toward raw v3, and the BatchNorm running statistics shifted to the new data.
- **Round 2** (distillation only, `KD_ONLY=1`; BatchNorm statistics frozen, `FREEZE_BN=1`; screen-heavy mix of about 80k crops; LR 5e-6; Lite 2,310 steps):
  - The distillation loss fell to 0.04, so the student matched its teacher closely while fake-quantized.
  - The exported float weights still lost 2.9 on `val` (94.76), 3.0 on `gate-en` and 4.4 on `gate-ja` (89.58). Its int8 G scored 95.06 on `val` and 88.92 on `gate-ja`.
  - The teacher file was checked: it scores exactly like b03.
- **Why it fails here:**
  - The weights adapt to Paddle's own fake-quant rounding (abs-max, moving-average scales).
  - The float export drops that rounding, and ONNX Runtime re-calibrates its own int8 scales. Neither file gets the compensation; both inherit the drift.
  - Adam also moves every weight by about the learning rate per step even when the gradient is near zero, so thousands of steps add drift.
- **What would work** (not done for 0.4.5):
  - Export the QAT graph with Paddle's trained scales as QDQ, instead of re-calibrating.
  - Or retrain with SGD at a much lower learning rate.
- **Medium round 2** (same recipe, 3,330 steps at batch 24) failed the same way:

| Set | shipped fp32 | QAT2 fp32 | QAT2 int8 |
|---|---|---|---|
| val | 97.57 | 95.90 | 94.66 |
| eval-fonts | 93.38 | 92.10 | 90.05 |
| gate-en | 97.78 | 96.29 | 95.05 |
| gate-ja | 93.56 | 88.19 | 86.80 |
| bctr-dev | 29.70 | 26.67 | 23.77 |

QAT2's int8 is worse than plain post-training int8 of the shipped model, so plain int8 is what ships.
