# OCR Lite vs Full (Medium): stress eval and speed, 2026-12-09

Measured by the AI Model Training session; copied here from its scratch output so it outlives the 30-day scratch wipe. Used by spec Part O2e (`docs0.4.6-implementation-spec.md`).

## Decisions (user)

- Both OCR models stay. The Full HF repo keeps rec-int8.
- Both HF model cards have a "Lite or full" section with these numbers (BetterRecall-OCR-1.0 commit 8fc2082, BetterRecall-OCR-1.0-Lite commit ecb3ec2).
- Full has more room to improve on real-world images (photos, video frames); it will be trained further and released as a later version.

## App guidance

- CPU: Lite (int8 or fp32). Full int8 is 2.6x slower than Lite int8 and gains at most 1.4 points; on blurred text it is 2.1 points worse.
- GPU/NPU: Full fp16. 2-4 points better on small, compressed and long screen text, 4-6 points better on zh/ja photo text, under 10 ms/line.
- Never Full fp32 on CPU: 52 ms/line in batches of 8, 374 ms single-line on 1 thread (ONNX Runtime).

## Speed (ms/line, batches of 8, worker-style buckets; Lite / Full)

| Runtime and device | Lite | Full |
|---|---|---|
| OpenVINO iGPU fp16 | 2.9 | 7.8 |
| OpenVINO iGPU int8 | 3.5 | 6.7 |
| OpenVINO NPU fp16 | 5.1 | 9.8 |
| OpenVINO CPU int8 | 3.6 | 9.6 |
| ORT CPU fp32 | 3.9 | 52.5 |
| ORT CPU int8 | 3.3 | 15.2 |

CTC agreement vs ORT fp32: int8 96.5-99.5 %, fp16 100 %.

## Stress eval (line accuracy %, 800 held-out lines per set)

Conditions: clean, h12 / h9 (text 12 px / 9 px high), jpeg20 (JPEG q20), h12jpeg (12 px + JPEG q35), blur, lowcon (low contrast), long3 (3 lines joined).

| Set | Condition | Lite fp32 | Full fp32 | Δ | Lite int8 | Full int8 | Δ | CER Lite/Full fp32 |
|---|---|---|---|---|---|---|---|---|
| val | clean | 97.5 | 97.4 | -0.1 | 97.1 | 97.0 | -0.1 | 0.44/0.35 |
| val | h12 | 88.2 | 89.8 | +1.5 | 86.9 | 87.8 | +0.9 | 1.83/1.48 |
| val | h9 | 67.6 | 73.0 | +5.4 | 66.2 | 68.1 | +1.9 | 7.08/5.44 |
| val | jpeg20 | 91.0 | 92.4 | +1.4 | 90.1 | 90.6 | +0.5 | 1.90/1.57 |
| val | h12jpeg | 52.2 | 57.6 | +5.4 | 50.6 | 53.1 | +2.5 | 15.80/14.19 |
| val | blur | 95.9 | 96.2 | +0.4 | 95.2 | 93.6 | -1.6 | 0.66/0.60 |
| val | lowcon | 96.4 | 97.0 | +0.6 | 95.8 | 96.5 | +0.8 | 0.55/0.39 |
| val | long3 | 88.3 | 89.8 | +1.5 | 85.7 | 85.7 | +0.0 | 0.66/0.53 |
| eval-fonts | clean | 91.8 | 91.5 | -0.2 | 91.4 | 90.9 | -0.5 | 1.01/1.02 |
| eval-fonts | h12 | 66.4 | 69.2 | +2.9 | 65.4 | 64.2 | -1.1 | 5.48/4.91 |
| eval-fonts | h9 | 39.4 | 44.0 | +4.6 | 37.4 | 38.8 | +1.4 | 15.90/13.75 |
| eval-fonts | jpeg20 | 77.1 | 78.8 | +1.6 | 75.0 | 76.4 | +1.4 | 4.80/4.32 |
| eval-fonts | h12jpeg | 24.6 | 28.0 | +3.4 | 23.4 | 24.0 | +0.6 | 29.84/28.40 |
| eval-fonts | blur | 87.9 | 88.8 | +0.9 | 86.0 | 81.5 | -4.5 | 1.66/1.45 |
| eval-fonts | lowcon | 90.0 | 91.5 | +1.5 | 88.5 | 89.6 | +1.1 | 1.35/1.08 |
| eval-fonts | long3 | 72.2 | 72.2 | +0.0 | 70.3 | 66.9 | -3.4 | 1.24/1.21 |
| eval-text | clean | 94.1 | 95.1 | +1.0 | 93.6 | 94.0 | +0.4 | 0.82/0.78 |
| eval-text | h12 | 76.4 | 77.9 | +1.5 | 75.1 | 73.8 | -1.4 | 3.40/2.99 |
| eval-text | h9 | 48.8 | 52.2 | +3.5 | 45.2 | 45.9 | +0.6 | 10.74/9.42 |
| eval-text | jpeg20 | 81.9 | 84.1 | +2.2 | 80.5 | 83.0 | +2.5 | 3.18/2.99 |
| eval-text | h12jpeg | 32.0 | 35.8 | +3.8 | 31.2 | 32.4 | +1.1 | 21.54/19.90 |
| eval-text | blur | 91.0 | 92.4 | +1.4 | 90.1 | 87.9 | -2.2 | 1.26/1.16 |
| eval-text | lowcon | 93.8 | 94.8 | +1.0 | 92.4 | 93.8 | +1.4 | 0.87/0.88 |
| eval-text | long3 | 77.4 | 80.1 | +2.6 | 78.9 | 78.2 | -0.8 | 1.01/1.06 |
| gate-en | clean | 96.2 | 97.4 | +1.1 | 96.0 | 96.8 | +0.8 | 0.71/0.52 |
| gate-en | h12 | 88.1 | 91.1 | +3.0 | 88.1 | 89.0 | +0.9 | 2.28/1.84 |
| gate-en | h9 | 71.5 | 74.9 | +3.4 | 70.0 | 71.6 | +1.6 | 7.36/5.79 |
| gate-en | jpeg20 | 90.9 | 91.5 | +0.6 | 90.1 | 89.0 | -1.1 | 3.28/2.91 |
| gate-en | h12jpeg | 57.6 | 60.5 | +2.9 | 58.1 | 57.0 | -1.1 | 15.16/13.63 |
| gate-en | blur | 94.0 | 95.1 | +1.1 | 93.1 | 93.1 | +0.0 | 1.15/0.85 |
| gate-en | lowcon | 96.4 | 97.2 | +0.9 | 96.0 | 96.8 | +0.8 | 0.67/0.62 |
| gate-en | long3 | 82.3 | 82.0 | -0.4 | 80.1 | 78.6 | -1.5 | 1.12/1.07 |
| gate-zh | clean | 98.6 | 99.2 | +0.6 | 98.6 | 99.0 | +0.4 | 0.22/0.13 |
| gate-zh | h12 | 95.1 | 97.4 | +2.2 | 94.8 | 96.1 | +1.4 | 0.82/0.45 |
| gate-zh | h9 | 77.6 | 83.4 | +5.8 | 74.9 | 79.9 | +5.0 | 4.85/3.16 |
| gate-zh | jpeg20 | 94.1 | 95.5 | +1.4 | 93.0 | 94.0 | +1.0 | 1.63/1.10 |
| gate-zh | h12jpeg | 50.5 | 60.0 | +9.5 | 49.1 | 53.6 | +4.5 | 17.34/13.97 |
| gate-zh | blur | 97.9 | 98.6 | +0.8 | 97.8 | 96.9 | -0.9 | 0.36/0.22 |
| gate-zh | lowcon | 97.9 | 99.0 | +1.1 | 97.6 | 98.4 | +0.8 | 0.36/0.17 |
| gate-zh | long3 | 92.1 | 95.5 | +3.4 | 89.8 | 93.6 | +3.8 | 0.49/0.28 |
| gate-ja | clean | 94.2 | 93.5 | -0.8 | 93.2 | 92.8 | -0.5 | 0.87/0.85 |
| gate-ja | h12 | 69.8 | 74.4 | +4.6 | 67.0 | 69.1 | +2.1 | 5.16/4.06 |
| gate-ja | h9 | 45.0 | 46.8 | +1.8 | 44.5 | 42.5 | -2.0 | 13.40/12.47 |
| gate-ja | jpeg20 | 81.2 | 82.2 | +1.0 | 80.4 | 81.0 | +0.6 | 3.60/3.28 |
| gate-ja | h12jpeg | 29.1 | 30.4 | +1.2 | 30.1 | 26.1 | -4.0 | 25.81/24.10 |
| gate-ja | blur | 90.1 | 90.4 | +0.2 | 88.5 | 85.4 | -3.1 | 1.64/1.63 |
| gate-ja | lowcon | 93.4 | 92.5 | -0.9 | 90.2 | 91.6 | +1.4 | 1.06/0.98 |
| gate-ja | long3 | 70.7 | 75.2 | +4.5 | 72.2 | 74.4 | +2.3 | 1.62/1.29 |

| Condition (mean of 6 sets) | Lite fp32 | Full fp32 | Δ | Lite int8 | Full int8 | Δ |
|---|---|---|---|---|---|---|
| clean | 95.4 | 95.7 | +0.3 | 95.0 | 95.1 | +0.1 |
| h12 | 80.7 | 83.3 | +2.6 | 79.5 | 80.0 | +0.5 |
| h9 | 58.3 | 62.4 | +4.1 | 56.4 | 57.8 | +1.4 |
| jpeg20 | 86.0 | 87.4 | +1.4 | 84.9 | 85.7 | +0.8 |
| h12jpeg | 41.0 | 45.4 | +4.4 | 40.4 | 41.0 | +0.6 |
| blur | 92.8 | 93.6 | +0.8 | 91.8 | 89.7 | -2.1 |
| lowcon | 94.6 | 95.3 | +0.7 | 93.4 | 94.4 | +1.0 |
| long3 | 80.5 | 82.5 | +1.9 | 79.5 | 79.6 | +0.1 |

## Latency (batch 8, ms/line, compile s, CTC agreement vs ORT fp32 %)

| model | runtime | prec | ms/line | compile s | agree % |
|---|---|---|---|---|---|
| lite | ORT-CPU | fp32 | 3.91 | 0.0 | 100.00 |
| lite | ORT-CPU | int8 | 3.31 | 0.0 | 98.50 |
| lite | OV-CPU | f32 | 4.70 | 0.2 | 100.00 |
| lite | OV-CPU | int8 | 3.63 | 0.5 | 98.50 |
| lite | OV-GPU.0 | f32 | 3.06 | 11.5 | 100.00 |
| lite | OV-GPU.0 | f16 | 2.93 | 11.5 | 100.00 |
| lite | OV-GPU.0 | int8 | 3.48 | 24.8 | 99.50 |
| lite | OV-NPU | f16 | 5.07 | 16.1 | 100.00 |
| lite | OV-NPU | int8 | 4.22 | 13.2 | 99.00 |
| full | ORT-CPU | fp32 | 52.47 | 0.0 | 100.00 |
| full | ORT-CPU | int8 | 15.15 | 0.0 | 97.00 |
| full | OV-CPU | f32 | 21.53 | 0.2 | 100.00 |
| full | OV-CPU | int8 | 9.61 | 0.7 | 97.50 |
| full | OV-GPU.0 | f32 | 10.44 | 12.7 | 100.00 |
| full | OV-GPU.0 | f16 | 7.78 | 14.3 | 100.00 |
| full | OV-GPU.0 | int8 | 6.69 | 28.4 | 96.50 |
| full | OV-NPU | f16 | 9.81 | 28.0 | 100.00 |
| full | OV-NPU | int8 | 9.02 | 23.4 | 98.00 |

ORT CPU, single line, 1 thread p50: lite fp32 11.6, lite int8 6.9, full fp32 374, full int8 31 ms.
