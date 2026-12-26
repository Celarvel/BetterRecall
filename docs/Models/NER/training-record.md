# NER 1.0: training record

The evaluation, the training runs ft1 to ft5 and all tables of BetterRecall NER 1.0. Short version: [1.0.md](1.0.md).

**ft5 is the model that ships.** Some sentences below were written while ft2 or ft4 was the choice. "Today" means the model that the app used before 0.4.5-beta.part3.

## Status on 2026-12-05

Written 2026-12-05, updated the same day. Model folder `ner`. Status: **ft5 chosen to ship** (replaces ft4 after the final round, [ft5, the model that ships (2026-12-05)](#ft5-the-model-that-ships-2026-12-05); decision 2026-12-05: swap the model and route every Redaction category through it; the small English/Portuguese ordinary-text rise is accepted). Model built and checked locally; **not uploaded** (waits for the maintainer). The last round, ft5 ([ft5, the model that ships (2026-12-05)](#ft5-the-model-that-ships-2026-12-05)), beat ft4 on real text and is the pick. The change in the agent followed in 0.4.5-beta.part3.

## Summary

- **Shipped model: ft5** ([ft5, the model that ships (2026-12-05)](#ft5-the-model-that-ships-2026-12-05); ft4 is superseded). [Method](#method) and [Results](#results) describe ft2, the first run that passed the synthetic eval. A real labelled eval ([Real labelled eval and ft4](#real-labelled-eval-and-ft4)) then showed ft2 losing real-text name recall in Russian, Chinese, Japanese and Korean; ft4 fixes most of that.

- The shipped model (Wismut/nym-pii-multilingual-small) misses most Vietnamese names and addresses. Vietnamese is not one of its 23 training languages. **Vietnamese names with tone marks: 40% found (clean text), 34% without diacritics, 4% in UPPERCASE.** Vietnamese addresses: 54%.
- Fine-tuned on the RTX 3050 with the same architecture, labels, tokenizer and ONNX format. **Names 78% → 99.8%, addresses 86% → 99.8% (Vietnamese 32% → 99.8% and 54% → 99.5%)**, and false positives on synthetic screen text drop from 64 to 34 painted chars per 1k non-PII chars.
- **Drop-in**: the new `model.onnx` works with today's worker unchanged (same graph, same 81 labels, same `manifest.json` apart from the model hash). It passes every gate in that mode.
- **All Redaction categories** (asked for 2026-12-04): the model already has a label for every `privacy.redact*` category, so no label extension is needed. Routing those labels through the worker, behind deterministic checks and with the regex detectors kept, gives (all languages): passwords 79 → 99%, IDs 52 → 87%, birth dates 83 → 91%, emails 92 → 99%, phones 72 → 88%, cards 85 → 86%. This needs worker and agent changes ([Worker and agent change for all redaction categories](#worker-and-agent-change-for-all-redaction-categories)) and approval.
- Gates ([Gates](#gates)): no language, context or noise group loses entity recall in any category; false positives on synthetic screen text drop in every group. On ordinary real text (Wikipedia and Tatoeba sentences), the painted rate drops overall (39.2 → 38.2 per 1k) but rises slightly for English (46.3 → 46.7) and Portuguese (27.9 → 28.1). Most of the added English paint is real names, places and biography birth dates ([What the fine-tuned model adds on ordinary English text](#what-the-fine-tuned-model-adds-on-ordinary-english-text)). **Strictly, that is a fail of the "must not rise" rule for en and pt; the maintainer decides.**
- ft2 export, superseded by ft4 (`model.onnx` 138,730,912 bytes, SHA-256 `a4e5a9c22fc254f79f137cc61ace12167ceadcfe87a4b14da1279b58e054f6be`, plus the unchanged `tokenizer.json`, `config.json`, `LICENSE` and a `manifest.json` with the new size and hash). Scripts in `scripts\`, raw results in `results\`.

## How the worker ran the model before 0.4.5

- Files: `model.onnx` = upstream `int8/model_int8.onnx` at revision `4348999`: token embedding INT8 (one per-tensor scale and zero point, `DequantizeLinear` after the `Gather`), every MatMul weight stored fp16 with a `Cast` to fp32, compute fp32. Inputs `input_ids`, `attention_mask` (int64, dynamic batch and length); output `logits` [batch, length, 81]. CPU only (ONNX Runtime).
- Tokenizer: `tokenizer.json`, Metaspace BPE with byte fallback, vocabulary pruned to 198,804 tokens; `<bos>` = 2, `<eos>` = 1. The Rust `BpeTokenizer` matches the Python `tokenizers` package.
- `PiiNer::find` (`rust/crates/br-worker/src/models/ner/pii_ner.rs`): joins the OCR lines with `\n`, tokenises once, runs windows of at most 510 tokens (`maxTokens` 512 minus bos/eos) cut at a line end when one falls in the second half of the window. Per token: softmax over all 81 logits, then the most likely label **among the mapped labels only** (`manifest.ner.entities`), kept when its probability is at least 0.3 (`MIN_TAG_PROBABILITY`, recall first). Consecutive tokens of the same base label form one span; a `B-` tag starts a new one. Spans are cut back to each line and sent as UTF-16 offsets with label `person` or `address`.
- Mapped labels today: GIVEN_NAME, SURNAME → `person`; STREET_ADDRESS, STREET_NAME, BUILDING_NUMBER, SECONDARY_ADDRESS, ZIP_CODE, CITY → `address`. All other categories come from the agent's regex detectors (`rust/crates/br-agent/src/privacy/redactor.rs`).
- `NerGate` (`ner_gate.rs`): a NER failure never loses OCR lines; a missing model is rechecked on the next frame, other failures back off 10 minutes, and pattern redaction keeps running.

## Method

### Eval set (never trained on)

- 8,400 synthetic screen texts, generated by `scripts\gen.py eval` (seed 777): the 10 app languages (vi, en, de, fr, es, pt-BR, ru, ja, zh-CN, ko) × 7 screen contexts (chat, email, form, map, shipping/order, contact list, plain UI with no PII) × OCR noise.
- Values from Faker locales (vi_VN plus a larger list of common Vietnamese surnames, middle and given names, because Faker's vi_VN pools are tiny and its `first_names` is broken), Luhn-valid card numbers, valid IBANs, national ID, passport, tax ID, password, birth date, email and phone shapes per language. Hard negatives: order and tracking numbers, version strings, prices, page counters, "Change password" without a value, ordinary dates and times.
- Held out from training: every template whose index mod 3 is 2, and every given name whose CRC32 mod 5 is 0. No eval document appears in the training data.
- Noise modes: clean; no diacritics (tones and `đ` removed); `ocrdrop` (Vietnamese letters with a dot below, a hook or two marks dropped, as the old `rec-main` did); NFD; UPPERCASE; spacing (lost and doubled spaces, spaces inside words); character confusions (l/I/1, O/0, e/c, S/5…); broken lines (a line cut at 1 to 3 spaces).
- Scoring (`scripts\evalner.py`) runs the ONNX model exactly as the worker does ([How the worker ran the model before 0.4.5](#how-the-worker-ran-the-model-before-045)) and a Python port of the agent's regex detectors (`scripts\redact.py`; `following` = the next line). An entity counts as found when at least 90% of its non-space characters are painted **by its own category** (so the per-category switches are honoured). FP/1k = painted non-space characters outside every PII span, per 1,000 non-PII characters (states and countries are neutral).
- Configurations: **today** = model with today's label map + regex; **base, all labels** = shipped model with every category label mapped, behind the gates of [Worker and agent change for all redaction categories](#worker-and-agent-change-for-all-redaction-categories), + regex; **fine-tuned** = fine-tuned model, all labels, gates, + regex.
- Ordinary real text for the false-positive check: 4,500 chunks of 3 to 6 lines, Vietnamese from the sister wikis (`eval-sister.txt`) and en/de/fr/es/pt Tatoeba eval sentences. No gold; the rate of painted characters is compared.

### Training

- Upstream has no PyTorch weights. `scripts\onnx2torch.py` rebuilds a `ModernBertForTokenClassification` (16 layers, hidden 384, vocabulary 198,804) from the upstream fp32 `model.onnx`: named initializers map directly, the 66 anonymous MatMul weights by node order. Torch vs ONNX Runtime: max |Δlogit| 1.6e-5, argmax agreement 100% at lengths 8 to 510.
- Data: 110,000 synthetic documents (`gen.py train`, seed 1, plus 30,000 extra Vietnamese with seed 2), training templates and names only; 60% of them get one or two random noise modes. Labels per token from the character spans (`B-` on the first token of a span, `I-` after). Replay: 20,000 chunks of Vietnamese Wikipedia and Tatoeba sentences in 10 Latin-script languages, trained only towards the frozen original model's outputs (KL divergence, temperature 2), to keep its behaviour on ordinary text.
- Settings (`scripts\train.py`): token embedding frozen (so the shipped INT8 embedding table stays bit-identical), 30.9M trainable parameters, AdamW lr 5e-5 with 5% warm-up and cosine decay, 3,000 steps of 24 synthetic + 8 replay sequences (max 256 tokens), bf16 autocast, 19 minutes on the RTX 3050 (3.5 GB).
- Run ft1 (first try) passed every recall gate but failed false positives on Korean, email and no-diacritics text. Two causes, both fixed for ft2: the no-diacritics noise decomposed Hangul syllables into jamo without moving the labels (generator bug; it also hit 140 Korean eval documents, so the eval was regenerated and the baseline re-scored), and dates after an address ("… trước ngày 15", "bis zum 15.") were swallowed into the address (the training data now adds date and time words after addresses). All numbers below are ft2 on the corrected eval.

### Export and parity

- `scripts\export.py` writes the fine-tuned weights into the **shipped** `model.onnx` graph: the fp16 MatMul initializers (`…_h`), the fp32 ones and the norm weights, by name; the INT8 embedding and every node stay as shipped. Self-test with the base weights: logits identical to the shipped file (max |Δ| 0.0).
- Fine-tuned ONNX (INT8 embedding, fp16 weights) vs fine-tuned PyTorch fp32 at lengths 8, 64, 129, 300, 510: argmax agreement 100%, 100%, 100%, 100%, 99.8%; max |Δlogit| 0.49 (the same INT8/fp16 rounding the shipped file has against upstream fp32). The eval numbers are measured on the exported ONNX file.
- Same graph and size, so speed is unchanged.

## Gates

`scripts\gate.py`: for every group (all, each language, context, noise, language × noise, language × context) and every category with at least 20 entities, entity recall must not drop; FP/1k must not rise per language, context and noise.

| Comparison | Recall drops | FP rises |
|---|---|---|
| Fine-tuned, today's label map (drop-in) vs today | 0 | 0 |
| Fine-tuned, all labels + gates + regex vs today | 0 | 0 |
| Fine-tuned, all labels except phones vs today | 0 | 0 |
| Ordinary real text, fine-tuned vs today | n/a | en +0.4, pt +0.2 per 1k (all others lower) |

## Results

### All documents

| Group | Model | Passwords | Cards | IDs | Birth dates | Emails | Phones | Names | Addresses | FP/1k |
|---|---|---|---|---|---|---|---|---|---|---|
| ALL | today | 78.9 | 84.5 | 51.9 | 82.5 | 91.6 | 72.0 | 78.1 | 86.3 | 64.4 |
| ALL | base, all labels | 85.7 | 87.9 | 86.4 | 84.1 | 98.8 | 92.4 | 78.1 | 86.3 | 73.0 |
| ALL | fine-tuned | 99.1 | 85.5 | 87.0 | 90.7 | 99.1 | 88.3 | 99.8 | 99.8 | 36.1 |

### Per language

| Group | Model | Passwords | Cards | IDs | Birth dates | Emails | Phones | Names | Addresses | FP/1k |
|---|---|---|---|---|---|---|---|---|---|---|
| de | today | 87.0 | 82.7 | 57.4 | 87.5 | 90.4 | 92.6 | 79.6 | 92.9 | 44.5 |
| de | base, all labels | 92.7 | 84.6 | 76.4 | 95.0 | 97.7 | 96.3 | 79.6 | 92.9 | 48.2 |
| de | fine-tuned | 100.0 | 82.7 | 73.0 | 95.0 | 99.1 | 93.7 | 99.6 | 99.9 | 31.8 |
| en | today | 41.4 | 87.0 | 88.8 | 77.5 | 92.6 | 33.8 | 85.8 | 96.3 | 44.5 |
| en | base, all labels | 58.6 | 92.6 | 95.0 | 82.5 | 99.1 | 82.8 | 85.8 | 96.3 | 52.3 |
| en | fine-tuned | 93.7 | 88.9 | 92.1 | 87.5 | 99.1 | 84.1 | 99.9 | 100.0 | 34.8 |
| es | today | 91.9 | 78.3 | 78.6 | 93.6 | 89.3 | 93.7 | 77.9 | 91.9 | 61.6 |
| es | base, all labels | 96.8 | 84.8 | 96.0 | 93.6 | 98.2 | 97.2 | 77.9 | 91.8 | 70.0 |
| es | fine-tuned | 99.2 | 78.3 | 93.2 | 97.9 | 99.1 | 94.4 | 99.8 | 99.9 | 35.6 |
| fr | today | 77.4 | 81.8 | 28.7 | 80.8 | 91.8 | 89.6 | 79.3 | 90.9 | 53.8 |
| fr | base, all labels | 85.5 | 85.5 | 90.1 | 80.8 | 99.4 | 95.4 | 79.3 | 90.8 | 61.4 |
| fr | fine-tuned | 99.2 | 83.6 | 79.3 | 94.2 | 99.1 | 90.3 | 99.6 | 99.8 | 35.0 |
| ja | today | 77.5 | 76.6 | 37.0 | 89.4 | 90.8 | 73.2 | 90.1 | 69.5 | 52.6 |
| ja | base, all labels | 86.3 | 80.9 | 89.9 | 91.5 | 98.8 | 100.0 | 90.1 | 69.5 | 62.2 |
| ja | fine-tuned | 100.0 | 83.0 | 91.1 | 91.5 | 98.2 | 99.0 | 100.0 | 99.5 | 25.4 |
| ko | today | 98.1 | 87.8 | 57.9 | 84.6 | 91.8 | 95.8 | 85.4 | 94.6 | 45.3 |
| ko | base, all labels | 99.1 | 93.9 | 88.4 | 84.6 | 97.7 | 99.5 | 85.4 | 94.6 | 62.3 |
| ko | fine-tuned | 100.0 | 87.8 | 91.4 | 84.6 | 99.4 | 99.5 | 100.0 | 100.0 | 26.0 |
| pt | today | 94.5 | 89.4 | 41.0 | 77.1 | 91.2 | 59.8 | 81.8 | 90.2 | 80.8 |
| pt | base, all labels | 97.7 | 89.4 | 61.1 | 77.1 | 99.4 | 95.4 | 81.8 | 90.1 | 91.6 |
| pt | fine-tuned | 100.0 | 89.4 | 93.6 | 91.7 | 99.1 | 60.7 | 99.8 | 99.7 | 38.6 |
| ru | today | 94.5 | 89.7 | 29.8 | 76.6 | 94.0 | 60.9 | 80.3 | 91.5 | 51.6 |
| ru | base, all labels | 96.1 | 94.9 | 86.9 | 80.9 | 100.0 | 91.1 | 80.3 | 91.5 | 60.9 |
| ru | fine-tuned | 100.0 | 89.7 | 76.2 | 85.1 | 99.0 | 66.9 | 99.9 | 99.9 | 44.4 |
| vi | today | 26.4 | 87.5 | 55.1 | 66.7 | 91.2 | 97.0 | 32.3 | 53.5 | 137.1 |
| vi | base, all labels | 44.0 | 87.5 | 88.6 | 66.7 | 98.9 | 98.6 | 32.3 | 53.5 | 144.5 |
| vi | fine-tuned | 98.4 | 87.5 | 88.6 | 88.2 | 99.4 | 98.6 | 99.8 | 99.5 | 42.7 |
| zh | today | 100.0 | 84.6 | 43.0 | 91.8 | 92.9 | 28.1 | 87.5 | 95.0 | 50.4 |
| zh | base, all labels | 100.0 | 86.5 | 92.3 | 91.8 | 98.8 | 69.3 | 87.5 | 95.0 | 61.4 |
| zh | fine-tuned | 100.0 | 84.6 | 92.3 | 91.8 | 99.7 | 97.6 | 100.0 | 100.0 | 39.8 |

### Per screen context

| Group | Model | Passwords | Cards | IDs | Birth dates | Emails | Phones | Names | Addresses | FP/1k |
|---|---|---|---|---|---|---|---|---|---|---|
| chat | today | 73.6 | - | 54.9 | - | - | - | 55.6 | 83.1 | 45.7 |
| chat | base, all labels | 81.0 | - | 83.9 | - | - | - | 55.6 | 83.1 | 46.2 |
| chat | fine-tuned | 98.3 | - | 85.9 | - | - | - | 99.3 | 99.4 | 29.1 |
| contacts | today | - | - | - | - | 91.1 | 64.6 | 77.9 | - | 94.8 |
| contacts | base, all labels | - | - | - | - | 99.3 | 89.4 | 77.9 | - | 94.8 |
| contacts | fine-tuned | - | - | - | - | 99.2 | 84.7 | 100.0 | - | 0.0 |
| email | today | 70.8 | - | 53.8 | - | 91.7 | 82.4 | 87.5 | 86.6 | 21.4 |
| email | base, all labels | 81.3 | - | 89.0 | - | 97.7 | 96.2 | 87.5 | 86.6 | 22.7 |
| email | fine-tuned | 99.3 | - | 91.5 | - | 99.2 | 94.4 | 100.0 | 99.8 | 4.2 |
| form | today | 87.7 | 84.5 | 50.1 | 82.5 | 93.0 | 81.9 | 96.0 | 86.3 | 47.6 |
| form | base, all labels | 92.0 | 87.9 | 86.7 | 84.1 | 99.6 | 97.1 | 96.0 | 86.3 | 47.7 |
| form | fine-tuned | 99.6 | 85.5 | 86.2 | 90.7 | 98.9 | 92.2 | 99.9 | 99.9 | 38.7 |
| map | today | - | - | - | - | - | 64.7 | - | 85.8 | 79.0 |
| map | base, all labels | - | - | - | - | - | 95.1 | - | 85.8 | 79.0 |
| map | fine-tuned | - | - | - | - | - | 84.9 | - | 99.9 | 0.6 |
| ship | today | - | - | - | - | - | 73.9 | 89.5 | 88.1 | 36.3 |
| ship | base, all labels | - | - | - | - | - | 90.8 | 89.5 | 87.9 | 129.9 |
| ship | fine-tuned | - | - | - | - | - | 88.8 | 99.9 | 100.0 | 36.1 |
| ui | today | - | - | - | - | - | - | - | - | 147.5 |
| ui | base, all labels | - | - | - | - | - | - | - | - | 147.8 |
| ui | fine-tuned | - | - | - | - | - | - | - | - | 116.2 |

### Per OCR noise

| Group | Model | Passwords | Cards | IDs | Birth dates | Emails | Phones | Names | Addresses | FP/1k |
|---|---|---|---|---|---|---|---|---|---|---|
| broken | today | 85.2 | 73.3 | 47.5 | 80.5 | 100.0 | 62.9 | 86.0 | 88.0 | 62.3 |
| broken | base, all labels | 89.4 | 73.3 | 75.5 | 83.1 | 100.0 | 83.2 | 86.0 | 88.0 | 69.9 |
| broken | fine-tuned | 100.0 | 73.3 | 81.2 | 89.6 | 100.0 | 80.2 | 99.8 | 99.8 | 30.9 |
| clean | today | 89.7 | 100.0 | 60.4 | 100.0 | 100.0 | 77.4 | 88.1 | 92.3 | 65.0 |
| clean | base, all labels | 92.9 | 100.0 | 94.6 | 100.0 | 100.0 | 94.2 | 88.1 | 92.3 | 73.8 |
| clean | fine-tuned | 100.0 | 100.0 | 95.2 | 100.0 | 100.0 | 91.8 | 100.0 | 99.9 | 40.0 |
| confuse | today | 80.9 | 67.0 | 40.9 | 74.3 | 92.0 | 60.0 | 86.5 | 90.7 | 67.1 |
| confuse | base, all labels | 89.9 | 68.1 | 75.3 | 75.7 | 98.7 | 94.0 | 86.5 | 90.7 | 75.4 |
| confuse | fine-tuned | 99.5 | 69.1 | 78.2 | 82.9 | 100.0 | 84.1 | 99.9 | 99.9 | 36.6 |
| nfd | today | 0.0 | 100.0 | 45.7 | 0.0 | 100.0 | 100.0 | 28.9 | 26.2 | 58.7 |
| nfd | base, all labels | 22.2 | 100.0 | 91.4 | 0.0 | 100.0 | 100.0 | 28.9 | 26.2 | 65.1 |
| nfd | fine-tuned | 100.0 | 100.0 | 88.6 | 87.5 | 100.0 | 100.0 | 99.7 | 100.0 | 17.6 |
| nodiac | today | 78.7 | 100.0 | 60.5 | 100.0 | 100.0 | 75.9 | 86.3 | 92.5 | 64.0 |
| nodiac | base, all labels | 85.0 | 100.0 | 92.2 | 100.0 | 100.0 | 94.6 | 86.3 | 92.4 | 74.4 |
| nodiac | fine-tuned | 100.0 | 100.0 | 95.6 | 100.0 | 100.0 | 92.4 | 99.9 | 100.0 | 36.4 |
| ocrdrop | today | 0.0 | 100.0 | 56.1 | 100.0 | 100.0 | 100.0 | 34.0 | 64.8 | 133.8 |
| ocrdrop | base, all labels | 23.5 | 100.0 | 85.4 | 100.0 | 100.0 | 100.0 | 34.0 | 64.8 | 140.8 |
| ocrdrop | fine-tuned | 94.1 | 100.0 | 97.6 | 100.0 | 100.0 | 100.0 | 99.5 | 99.5 | 29.5 |
| spacing | today | 68.3 | 68.1 | 42.1 | 41.7 | 55.2 | 74.2 | 82.1 | 90.8 | 59.0 |
| spacing | base, all labels | 79.8 | 91.3 | 89.2 | 48.6 | 93.5 | 92.8 | 82.1 | 90.8 | 69.1 |
| spacing | fine-tuned | 98.1 | 72.5 | 75.3 | 68.1 | 94.5 | 87.9 | 99.8 | 99.7 | 29.9 |
| upper | today | 88.0 | 100.0 | 60.0 | 100.0 | 100.0 | 77.1 | 46.4 | 70.1 | 64.0 |
| upper | base, all labels | 90.1 | 100.0 | 91.7 | 100.0 | 100.0 | 94.0 | 46.4 | 70.0 | 71.0 |
| upper | fine-tuned | 97.4 | 100.0 | 95.9 | 100.0 | 100.0 | 91.4 | 99.7 | 99.7 | 45.4 |

### Vietnamese names and addresses by OCR noise (the v0.4.5 OCR plan question)

| Noise | today names | fine-tuned names | today addresses | fine-tuned addresses |
|---|---|---|---|---|
| broken | 39.4 | 100.0 | 58.3 | 99.6 |
| clean | 40.1 | 100.0 | 67.3 | 99.6 |
| confuse | 39.8 | 100.0 | 62.2 | 99.6 |
| nfd | 28.9 | 99.7 | 26.2 | 100.0 |
| nodiac | 33.5 | 99.7 | 67.0 | 99.5 |
| ocrdrop | 34.0 | 99.5 | 64.8 | 99.5 |
| spacing | 38.0 | 99.7 | 63.3 | 99.1 |
| upper | 4.2 | 99.4 | 14.3 | 99.0 |

### Ordinary real text (no gold; painted non-space chars per 1k)

| Group | today | fine-tuned, all labels |
|---|---|---|
| ALL | 39.2 | 38.2 |
| lang=de | 23.6 | 23.2 |
| lang=en | 46.3 | 46.7 |
| lang=es | 31.3 | 30.9 |
| lang=fr | 21.6 | 21.2 |
| lang=pt | 27.9 | 28.1 |
| lang=vi | 51.9 | 49.8 |

### What the fine-tuned model adds on ordinary English text

Spans the fine-tuned model paints in the English real-text set that today's setup does not, most frequent first: "Tom" (Tatoeba's stock name), other names of people and places, dates in biography sentences as birth dates, "District", plus a few real false positives ("Muslim", "Medium Sea", "Samogitian"). It also stops painting some fragments today's setup paints. The rate is a proxy: this text contains real names, so a higher rate is partly better recall.

## Worker and agent change for all redaction categories

One NER pass already runs per OCR frame; only the label map limits it to names and addresses.

- Manifest: extend `ner.entities` to map every category label: PASSWORD, PIN, CVV, API_KEY → `password`; CREDIT_DEBIT_CARD → `card`; IBAN → `iban` (own label, so the agent can apply `iban_span`); SSN, GOVERNMENT_ID, PASSPORT, TAX_ID, DRIVERS_LICENSE → `id`; DATE_OF_BIRTH → `birthDate`; EMAIL → `email`; PHONE, FAX_NUMBER → `phone`; names and addresses as today. The worker code reads the map from the manifest, so the worker needs no change to emit the new labels; the agent ignores labels it does not know today. Note: mapping more labels changes which label wins per token (the arg-max runs over mapped labels only), which is why the eval scores names and addresses again under the full map.
- Agent (`redactor.rs`, `Redactor::apply`): keep each entity whose label's switch is on, after a deterministic gate where one exists. Gates used in this eval (`scripts\evalner.py`, `gate()`):
  - card: whole digit groups that pass `card_spans` (13 to 19 digits, first digit 2 to 6, Luhn);
  - IBAN: `iban_span` (known country code, mod 97);
  - other IDs: at least 4 digits;
  - birth date: only the parts matched by the agent's date patterns;
  - phone: 9 to 15 digits (as the regex) and not right after `#`, `№`, `N°` or `Nº` (order numbers). With only 7 digits required, order and tracking numbers in shipping screens raised FP in es, fr, pt and ru;
  - email: contains `@`;
  - password, names, addresses: none.
- Regex detectors stay in every case: their spans are added to the model's (union), so a category never loses what the regex finds, and they remain the only detectors when the model is missing or fails (today's `NerGate` fail policy).
- Password boxes in the active window stay UI detection, outside the model.
- Alternative if phones should stay regex-only: the gate still passes (row 3 in [Gates](#gates)), phone recall stays at today's 72%.

## Limits

- The eval is synthetic. Templates, given names and seeds are held out, but the eval comes from the same generator family as the training data, so 99%+ is an upper bound for real screens. No real labelled Vietnamese screen text exists yet; 50 to 100 hand-checked real screenshots (as planned for OCR) would be the next check.
- Category coverage per language follows the generator: e.g. national-ID formats are one or two shapes per language; Korean and Japanese addresses are labelled as one street span.
- Upstream's own benchmarks (ai4privacy, REDACT) were not re-run.
- The ordinary-text set has no gold labels ([What the fine-tuned model adds on ordinary English text](#what-the-fine-tuned-model-adds-on-ordinary-english-text)); [Real labelled eval and ft4](#real-labelled-eval-and-ft4) adds a real labelled eval.
- ft4 still finds fewer real names than today in Japanese (−5.0 points), Korean (−3.1) and Chinese (−1.4) on the real labelled set ([Real labelled eval and ft4](#real-labelled-eval-and-ft4)).
- Cards: the model adds little over the Luhn regex; card recall under spacing noise stays at today's level (72.5%).

## Data and licences

- Base model: Wismut/nym-pii-multilingual-small, MIT; the fine-tune keeps MIT and its `LICENSE`.
- Faker (MIT) values and own templates; own list of common Vietnamese name parts.
- Replay and real-text check: Vietnamese Wikipedia and its sister wikis (CC BY-SA 4.0) and Tatoeba sentences (CC BY 2.0 FR), already on disk for the OCR work. Both allow commercial use. Text is used only as model input; nothing is redistributed.
- ft4 replay adds Tatoeba Russian, Japanese, Chinese and Korean sentences (CC BY 2.0 FR), downloaded 2026-12-05.
- Real labelled eval (eval only, never trained on): WikiANN test splits (`unimelb-nlp/wikiann`, licence not stated on the card), Universal NER test files (CC BY-SA 4.0), PhoNER_COVID19 test (VinAI research release).
- No research-only or unclear-licence dataset was used for training.

## Reproduce

The scripts are not in this repository, Python 3.12 with torch 2.5.1+cu121, transformers 5.5.4, onnxruntime 1.32, tokenizers, faker 40.69, `regex`.

1. `onnx2torch.py <upstream snapshot> <base-torch>`
2. `gen.py eval 8400 eval2.jsonl`; `gen.py train 80000 train2.jsonl 1`; `GEN_LANGS=vi gen.py train 30000 train2_vi.jsonl 2`; `replay.py replay_train.jsonl replay_eval.jsonl`
3. `TRAIN=train_all2.jsonl EVAL=eval2.jsonl run_ft.sh ft2 --steps 3000 --lr 5e-5` (waits for a free GPU, trains, exports, scores)
4. `gate.py base2b_res.json ft2b_res.json cur all`; `tables.py …` for the tables above
5. ft4: `GEN_LANGS=vi gen.py train 30000 train3_vi.jsonl 2` (adds initials), `train_all3` = `train2` + `train3_vi`; `replay2.py replay2_train.jsonl replay2_eval.jsonl`; `realgold.py realgold2.jsonl 2000`; `TRAIN=train_all3.jsonl EVAL=eval2.jsonl REPLAY=replay2_train.jsonl REVAL=replay2_eval.jsonl GOLD=realgold2.jsonl run_ft.sh ft4 --steps 3000 --lr 5e-5 --rbs 12 --kd 2`; `goldtab.py today=base_gold2.json ft4=ft4_gold.json`

## Publication and accepted losses

- Uploaded 2026-12-05 on the maintainer's go-ahead: [Celarvel/BetterRecall-NER-1.0](https://huggingface.co/Celarvel/BetterRecall-NER-1.0) at revision `ffafad75590f7fa57bf60218246e6ca11184d35b`, with `model.onnx` (ft5) and `model-int8-mixed.onnx` ([INT8 mixed variant of ft5 (2026-12-05; ships alongside ft5)](#int8-mixed-variant-of-ft5-2026-12-05-ships-alongside-ft5)), model card and banner. Still to do: `model_catalog.py` and `export_ner.py` source and hash updates.
- Settled 2026-12-05: swap the model, all categories through it (phones included), English/Portuguese ordinary-text rise accepted.
- 2026-12-05: the maintainer asked for one final round to make the synthetic gains carry over to real text: ft5 ([ft5, the model that ships (2026-12-05)](#ft5-the-model-that-ships-2026-12-05)), done; it ships.
- Open: Korean real names stay below today (53.8 → 51.1), and Japanese (−1.3) and Chinese GSDSIMP (−1.5) are slightly below. Accept, or not.

## Real labelled eval and ft4

### Real labelled set

`scripts\realgold.py` builds 8,435 documents of 4 lines each from real text with gold person spans (eval only):

- WikiANN test, all 10 app languages, 2,000 sentences each (Wikipedia; labels are automatic, so some are wrong);
- Universal NER test, human labels: English EWT (web forums, reviews, emails), English/German/Portuguese/Russian/Chinese PUD, Portuguese Bosque, Chinese GSDSIMP;
- PhoNER_COVID19 test, human labels, Vietnamese news (patient names, mostly as initials such as "N.H.P.", and locations).

Person → names. PhoNER locations that start with an administrative or street word (phường, quận, xã, huyện, đường, số, ngõ, hẻm…) → addresses, scored on the part after that word. Every other entity (places, organisations) is neutral. FP/1k counts painted characters outside every gold entity, so dates, numbers and words painted wrongly all count. Scoring is the same worker-faithful code as [Eval set (never trained on)](#eval-set-never-trained-on), with every category mapped and the [Worker and agent change for all redaction categories](#worker-and-agent-change-for-all-redaction-categories) gates.

### What it found about ft2

ft2 cut false positives (30.3 → 25.6 per 1k) but lost real name recall: Russian UNER-PUD 80.0 → 73.7, Chinese GSDSIMP 85.4 → 79.0, Japanese 76.9 → 73.8, Korean 53.8 → 50.3, Vietnamese news initials 10.4 → 8.2. Its replay had no Russian, Japanese, Chinese or Korean text. Blending ft2 with the original weights (0.7 and 0.85) did not remove the English/Portuguese ordinary-text rise either.

### ft4 recipe

ft2's recipe plus: Tatoeba Russian, Japanese, Chinese and Korean sentences in the replay (28,000 chunks in all), 12 replay sequences per step instead of 8, KD weight 2 instead of 1, and Vietnamese names written as initials ("N.H.P.", 8% of Vietnamese training names). Same steps, learning rate and frozen embedding. Export parity against PyTorch fp32: argmax agreement 100% at every tested length, max |Δlogit| 0.16.

### Results (all categories mapped, gates, regex)

Names and addresses recall in %, entity count in brackets; FP/1k as above.

| Group | today names | today addr | today FP/1k | ft2 names | ft2 addr | ft2 FP/1k | ft4 names | ft4 addr | ft4 FP/1k |
|---|---|---|---|---|---|---|---|---|---|
| ALL | 77.3 (12301) | 62.3 (945) | 30.3 | 76.4 (12301) | 65.9 (945) | 25.6 | 77.2 (12301) | 63.6 (945) | 26.1 |
| de | 86.5 (1342) | - | 12.5 | 87.1 (1342) | - | 10.2 | 87.1 (1342) | - | 10.6 |
| en | 80.6 (2102) | - | 19.2 | 81.3 (2102) | - | 17.8 | 81.7 (2102) | - | 17.9 |
| es | 84.2 (761) | - | 66.1 | 83.2 (761) | - | 47.8 | 84.9 (761) | - | 51.5 |
| fr | 81.0 (918) | - | 73.0 | 81.2 (918) | - | 48.5 | 81.7 (918) | - | 53.7 |
| ja | 76.9 (837) | - | 119.2 | 73.8 (837) | - | 116.1 | 71.9 (837) | - | 119.3 |
| ko | 53.8 (923) | - | 109.1 | 50.3 (923) | - | 95.1 | 50.7 (923) | - | 94.3 |
| pt | 82.7 (1735) | - | 13.0 | 82.4 (1735) | - | 10.6 | 83.3 (1735) | - | 11.0 |
| ru | 77.0 (1102) | - | 19.8 | 75.0 (1102) | - | 17.6 | 77.9 (1102) | - | 17.9 |
| vi | 56.5 (1097) | 62.3 (945) | 33.8 | 55.7 (1097) | 65.9 (945) | 24.0 | 58.9 (1097) | 63.6 (945) | 23.3 |
| zh | 82.3 (1484) | - | 62.1 | 80.1 (1484) | - | 56.5 | 80.9 (1484) | - | 60.3 |
| phoner | 10.4 (318) | 62.3 (945) | 23.4 | 8.2 (318) | 65.9 (945) | 15.4 | 17.6 (318) | 63.6 (945) | 14.4 |
| uner-bosque | 87.6 (442) | - | 2.2 | 85.7 (442) | - | 1.6 | 88.0 (442) | - | 1.7 |
| uner-ewt | 76.1 (791) | - | 18.5 | 78.3 (791) | - | 18.0 | 77.9 (791) | - | 17.7 |
| uner-gsdsimp | 85.4 (205) | - | 12.2 | 79.0 (205) | - | 10.6 | 82.4 (205) | - | 10.0 |
| uner-pud | 83.4 (2132) | - | 5.6 | 81.6 (2132) | - | 5.0 | 83.0 (2132) | - | 5.4 |
| wikiann | 77.6 (8413) | - | 87.6 | 76.9 (8413) | - | 75.9 | 77.3 (8413) | - | 78.3 |
| de|uner-pud | 85.9 (418) | - | 5.0 | 84.9 (418) | - | 4.8 | 85.9 (418) | - | 5.0 |

Wrong paint by category, all documents (per 1k non-entity characters): today names 13.7, addresses 13.6, passwords 0.9; ft4 names 11.8, addresses 10.7, passwords 1.6. The others are below 1.2 and unchanged.

Synthetic eval ([Eval set (never trained on)](#eval-set-never-trained-on)), ft4 vs ft2, all categories: passwords 98.7 (ft2 99.1), cards 85.5, IDs 87.3 (87.0), birth dates 90.7, emails 99.1, phones 88.3, names 99.8, addresses 99.8; FP 36.4 per 1k (36.1). Gates against today: no recall drop; one FP rise, shipping screens 36.3 → 38.1 per 1k.

Ordinary text without gold ([Ordinary real text (no gold; painted non-space chars per 1k)](#ordinary-real-text-no-gold-painted-non-space-chars-per-1k), now with Russian, Japanese, Chinese and Korean Tatoeba), today → ft4 per 1k: all 35.2 → 34.2; en 46.4 → 46.1, pt 27.9 → 28.2, de 23.7 → 24.2, fr 21.6 → 21.7, ru 12.0 → 12.0, ja 18.1 → 17.8, zh 31.2 → 30.2, ko 32.3 → 28.6, vi 52.1 → 49.9.

### Verdict on ft4, replaced by ft5

ft4 was the pick until ft5. Compared with today, overall real name recall is level (77.3 → 77.2), with gains in Vietnamese (56.5 → 58.9; news initials 10.4 → 17.6), English, German, Spanish, French, Portuguese and Russian. Vietnamese news addresses rise from 62.3 to 63.6, and wrong paint on real text drops from 30.3 to 26.1 per 1k. Remaining losses: names in Japanese 76.9 → 71.9, Korean 53.8 → 50.7 and Chinese 82.3 → 80.9, with Japanese and Chinese FP about level. So the strict "no group loses recall" gate is not met on real text for those three languages.

ft4 export (`model.onnx` 138,730,912 bytes, SHA-256 `88fe8ac2c48b51fda271c2d247f1a535526264506a9c0376a3eac4f6bd5ca61d`, unchanged `tokenizer.json`, `config.json`, `LICENSE`, and `manifest.json` with that hash and the [Worker and agent change for all redaction categories](#worker-and-agent-change-for-all-redaction-categories) label map). Scripts in `scripts\`, raw results in `results\`.

### Full stats: synthetic eval and ordinary text

Synthetic eval ([Eval set (never trained on)](#eval-set-never-trained-on)), entity recall in %; today = shipped model with today's label map + regex; ft2 and ft4 = every category mapped, [Worker and agent change for all redaction categories](#worker-and-agent-change-for-all-redaction-categories) gates, + regex. FP/1k as in [Eval set (never trained on)](#eval-set-never-trained-on).

| Group | Model | Passwords | Cards | IDs | Birth dates | Emails | Phones | Names | Addresses | FP/1k |
|---|---|---|---|---|---|---|---|---|---|---|
| ALL | today | 78.9 | 84.5 | 51.9 | 82.5 | 91.6 | 72.0 | 78.1 | 86.3 | 64.4 |
| ALL | ft2 | 99.1 | 85.5 | 87.0 | 90.7 | 99.1 | 88.3 | 99.8 | 99.8 | 36.1 |
| ALL | ft4 | 98.7 | 85.5 | 87.3 | 90.7 | 99.1 | 88.3 | 99.8 | 99.8 | 36.4 |
| de | today | 87.0 | 82.7 | 57.4 | 87.5 | 90.4 | 92.6 | 79.6 | 92.9 | 44.5 |
| de | ft2 | 100.0 | 82.7 | 73.0 | 95.0 | 99.1 | 93.7 | 99.6 | 99.9 | 31.8 |
| de | ft4 | 100.0 | 82.7 | 73.0 | 95.0 | 99.1 | 93.7 | 99.6 | 99.7 | 31.3 |
| en | today | 41.4 | 87.0 | 88.8 | 77.5 | 92.6 | 33.8 | 85.8 | 96.3 | 44.5 |
| en | ft2 | 93.7 | 88.9 | 92.1 | 87.5 | 99.1 | 84.1 | 99.9 | 100.0 | 34.8 |
| en | ft4 | 91.9 | 88.9 | 92.1 | 87.5 | 99.1 | 84.1 | 99.9 | 99.9 | 35.2 |
| es | today | 91.9 | 78.3 | 78.6 | 93.6 | 89.3 | 93.7 | 77.9 | 91.9 | 61.6 |
| es | ft2 | 99.2 | 78.3 | 93.2 | 97.9 | 99.1 | 94.4 | 99.8 | 99.9 | 35.6 |
| es | ft4 | 99.2 | 78.3 | 93.2 | 97.9 | 99.1 | 94.4 | 99.8 | 100.0 | 35.3 |
| fr | today | 77.4 | 81.8 | 28.7 | 80.8 | 91.8 | 89.6 | 79.3 | 90.9 | 53.8 |
| fr | ft2 | 99.2 | 83.6 | 79.3 | 94.2 | 99.1 | 90.3 | 99.6 | 99.8 | 35.0 |
| fr | ft4 | 99.2 | 83.6 | 79.0 | 94.2 | 99.1 | 90.3 | 99.7 | 99.7 | 35.0 |
| ja | today | 77.5 | 76.6 | 37.0 | 89.4 | 90.8 | 73.2 | 90.1 | 69.5 | 52.6 |
| ja | ft2 | 100.0 | 83.0 | 91.1 | 91.5 | 98.2 | 99.0 | 100.0 | 99.5 | 25.4 |
| ja | ft4 | 100.0 | 83.0 | 91.1 | 91.5 | 98.2 | 99.0 | 100.0 | 99.5 | 25.9 |
| ko | today | 98.1 | 87.8 | 57.9 | 84.6 | 91.8 | 95.8 | 85.4 | 94.6 | 45.3 |
| ko | ft2 | 100.0 | 87.8 | 91.4 | 84.6 | 99.4 | 99.5 | 100.0 | 100.0 | 26.0 |
| ko | ft4 | 100.0 | 87.8 | 92.0 | 84.6 | 99.4 | 99.5 | 99.9 | 99.9 | 25.3 |
| pt | today | 94.5 | 89.4 | 41.0 | 77.1 | 91.2 | 59.8 | 81.8 | 90.2 | 80.8 |
| pt | ft2 | 100.0 | 89.4 | 93.6 | 91.7 | 99.1 | 60.7 | 99.8 | 99.7 | 38.6 |
| pt | ft4 | 100.0 | 89.4 | 93.9 | 91.7 | 99.1 | 60.7 | 99.7 | 99.7 | 38.7 |
| ru | today | 94.5 | 89.7 | 29.8 | 76.6 | 94.0 | 60.9 | 80.3 | 91.5 | 51.6 |
| ru | ft2 | 100.0 | 89.7 | 76.2 | 85.1 | 99.0 | 66.9 | 99.9 | 99.9 | 44.4 |
| ru | ft4 | 99.2 | 89.7 | 75.9 | 85.1 | 99.0 | 66.9 | 99.9 | 99.9 | 43.8 |
| vi | today | 26.4 | 87.5 | 55.1 | 66.7 | 91.2 | 97.0 | 32.3 | 53.5 | 137.1 |
| vi | ft2 | 98.4 | 87.5 | 88.6 | 88.2 | 99.4 | 98.6 | 99.8 | 99.5 | 42.7 |
| vi | ft4 | 97.6 | 87.5 | 90.8 | 88.2 | 99.4 | 98.6 | 99.7 | 99.8 | 45.8 |
| zh | today | 100.0 | 84.6 | 43.0 | 91.8 | 92.9 | 28.1 | 87.5 | 95.0 | 50.4 |
| zh | ft2 | 100.0 | 84.6 | 92.3 | 91.8 | 99.7 | 97.6 | 100.0 | 100.0 | 39.8 |
| zh | ft4 | 100.0 | 84.6 | 92.3 | 91.8 | 99.7 | 97.4 | 99.8 | 100.0 | 42.3 |
| chat | today | 73.6 | - | 54.9 | - | - | - | 55.6 | 83.1 | 45.7 |
| chat | ft2 | 98.3 | - | 85.9 | - | - | - | 99.3 | 99.4 | 29.1 |
| chat | ft4 | 98.1 | - | 86.7 | - | - | - | 99.1 | 99.4 | 29.6 |
| contacts | today | - | - | - | - | 91.1 | 64.6 | 77.9 | - | 94.8 |
| contacts | ft2 | - | - | - | - | 99.2 | 84.7 | 100.0 | - | 0.0 |
| contacts | ft4 | - | - | - | - | 99.2 | 84.7 | 100.0 | - | 0.4 |
| email | today | 70.8 | - | 53.8 | - | 91.7 | 82.4 | 87.5 | 86.6 | 21.4 |
| email | ft2 | 99.3 | - | 91.5 | - | 99.2 | 94.4 | 100.0 | 99.8 | 4.2 |
| email | ft4 | 98.5 | - | 92.0 | - | 99.2 | 94.3 | 100.0 | 99.8 | 4.0 |
| form | today | 87.7 | 84.5 | 50.1 | 82.5 | 93.0 | 81.9 | 96.0 | 86.3 | 47.6 |
| form | ft2 | 99.6 | 85.5 | 86.2 | 90.7 | 98.9 | 92.2 | 99.9 | 99.9 | 38.7 |
| form | ft4 | 99.4 | 85.5 | 86.1 | 90.7 | 98.9 | 92.2 | 99.9 | 99.6 | 39.1 |
| map | today | - | - | - | - | - | 64.7 | - | 85.8 | 79.0 |
| map | ft2 | - | - | - | - | - | 84.9 | - | 99.9 | 0.6 |
| map | ft4 | - | - | - | - | - | 84.9 | - | 99.9 | 0.9 |
| ship | today | - | - | - | - | - | 73.9 | 89.5 | 88.1 | 36.3 |
| ship | ft2 | - | - | - | - | - | 88.8 | 99.9 | 100.0 | 36.1 |
| ship | ft4 | - | - | - | - | - | 88.8 | 100.0 | 99.9 | 38.1 |
| ui | today | - | - | - | - | - | - | - | - | 147.5 |
| ui | ft2 | - | - | - | - | - | - | - | - | 116.2 |
| ui | ft4 | - | - | - | - | - | - | - | - | 116.3 |
| broken | today | 85.2 | 73.3 | 47.5 | 80.5 | 100.0 | 62.9 | 86.0 | 88.0 | 62.3 |
| broken | ft2 | 100.0 | 73.3 | 81.2 | 89.6 | 100.0 | 80.2 | 99.8 | 99.8 | 30.9 |
| broken | ft4 | 100.0 | 73.3 | 81.4 | 89.6 | 100.0 | 80.2 | 99.8 | 99.9 | 31.9 |
| clean | today | 89.7 | 100.0 | 60.4 | 100.0 | 100.0 | 77.4 | 88.1 | 92.3 | 65.0 |
| clean | ft2 | 100.0 | 100.0 | 95.2 | 100.0 | 100.0 | 91.8 | 100.0 | 99.9 | 40.0 |
| clean | ft4 | 100.0 | 100.0 | 95.4 | 100.0 | 100.0 | 91.8 | 100.0 | 100.0 | 39.9 |
| confuse | today | 80.9 | 67.0 | 40.9 | 74.3 | 92.0 | 60.0 | 86.5 | 90.7 | 67.1 |
| confuse | ft2 | 99.5 | 69.1 | 78.2 | 82.9 | 100.0 | 84.1 | 99.9 | 99.9 | 36.6 |
| confuse | ft4 | 99.5 | 69.1 | 78.9 | 82.9 | 100.0 | 84.1 | 100.0 | 99.9 | 37.3 |
| nfd | today | 0.0 | 100.0 | 45.7 | 0.0 | 100.0 | 100.0 | 28.9 | 26.2 | 58.7 |
| nfd | ft2 | 100.0 | 100.0 | 88.6 | 87.5 | 100.0 | 100.0 | 99.7 | 100.0 | 17.6 |
| nfd | ft4 | 100.0 | 100.0 | 97.1 | 87.5 | 100.0 | 100.0 | 99.4 | 100.0 | 18.7 |
| nodiac | today | 78.7 | 100.0 | 60.5 | 100.0 | 100.0 | 75.9 | 86.3 | 92.5 | 64.0 |
| nodiac | ft2 | 100.0 | 100.0 | 95.6 | 100.0 | 100.0 | 92.4 | 99.9 | 100.0 | 36.4 |
| nodiac | ft4 | 100.0 | 100.0 | 95.8 | 100.0 | 100.0 | 92.4 | 99.8 | 100.0 | 36.9 |
| ocrdrop | today | 0.0 | 100.0 | 56.1 | 100.0 | 100.0 | 100.0 | 34.0 | 64.8 | 133.8 |
| ocrdrop | ft2 | 94.1 | 100.0 | 97.6 | 100.0 | 100.0 | 100.0 | 99.5 | 99.5 | 29.5 |
| ocrdrop | ft4 | 94.1 | 100.0 | 97.6 | 100.0 | 100.0 | 100.0 | 99.5 | 100.0 | 37.9 |
| spacing | today | 68.3 | 68.1 | 42.1 | 41.7 | 55.2 | 74.2 | 82.1 | 90.8 | 59.0 |
| spacing | ft2 | 98.1 | 72.5 | 75.3 | 68.1 | 94.5 | 87.9 | 99.8 | 99.7 | 29.9 |
| spacing | ft4 | 97.6 | 72.5 | 75.1 | 68.1 | 94.5 | 87.9 | 99.7 | 99.5 | 30.4 |
| upper | today | 88.0 | 100.0 | 60.0 | 100.0 | 100.0 | 77.1 | 46.4 | 70.1 | 64.0 |
| upper | ft2 | 97.4 | 100.0 | 95.9 | 100.0 | 100.0 | 91.4 | 99.7 | 99.7 | 45.4 |
| upper | ft4 | 95.8 | 100.0 | 95.8 | 100.0 | 100.0 | 91.3 | 99.6 | 99.7 | 44.3 |

Ordinary text without gold (Tatoeba and Vietnamese sister wikis, painted non-space chars per 1k):

| Model | ALL | vi | en | de | fr | es | pt | ru | ja | zh | ko |
|---|---|---|---|---|---|---|---|---|---|---|---|
| today | 35.1 | 51.9 | 46.3 | 23.6 | 21.6 | 31.3 | 27.9 | 11.9 | 18.1 | 31.2 | 32.3 |
| ft2 | 34.2 | 49.8 | 46.7 | 23.2 | 21.2 | 30.9 | 28.1 | 12.6 | 18.8 | 30.9 | 28.1 |
| ft4 | 34.2 | 49.9 | 46.1 | 24.2 | 21.7 | 30.3 | 28.2 | 12.0 | 17.8 | 30.2 | 28.6 |

### ft5, the model that ships (2026-12-05)

Goal: make the synthetic gains carry over to real text, mainly the Japanese, Korean and Chinese name losses. ft4's recipe plus a third training stream of real sentences with labelled names (`scripts\realsub.py`, `sub_train.jsonl`): 35,000 chunks of 3 to 6 Tatoeba sentences (training splits only; 10 app languages, Vietnamese from Tatoeba `vie`), where Tatoeba's stock names (Tom, Mary, トム, 汤姆, 톰, Том…) are kept or swapped for locale names (given name, full name, and for ja/zh/ko transliterated foreign names such as ジョン・スミス, 约翰·史密斯); 124,281 labelled name spans. `scripts\train5.py` applies cross-entropy only on those spans and teacher KD on every other token, so unlabelled names in the same sentences are not taught as "not a name". 8 such sequences per step, with the synthetic 24 and replay 12; 3,000 steps. Expected side effect: the ordinary-text rate rises, because Tatoeba's names (Tom…) are now painted on purpose; the real labelled set ([Results (all categories mapped, gates, regex)](#results-all-categories-mapped-gates-regex)) is the measure.

Export parity against PyTorch fp32: argmax agreement 100% at every tested length, max |Δlogit| 0.19.

**Real labelled set** ([Real labelled set](#real-labelled-set); all categories mapped, gates, regex; names and addresses recall in %, entity count in brackets):

| Group | today names | today addr | today FP/1k | ft4 names | ft4 addr | ft4 FP/1k | ft5 names | ft5 addr | ft5 FP/1k |
|---|---|---|---|---|---|---|---|---|---|
| ALL | 77.3 (12301) | 62.3 (945) | 30.3 | 77.2 (12301) | 63.6 (945) | 26.1 | 78.2 (12301) | 65.2 (945) | 26.3 |
| de | 86.5 (1342) | - | 12.5 | 87.1 (1342) | - | 10.6 | 87.8 (1342) | - | 10.7 |
| en | 80.6 (2102) | - | 19.2 | 81.7 (2102) | - | 17.9 | 82.2 (2102) | - | 18.0 |
| es | 84.2 (761) | - | 66.1 | 84.9 (761) | - | 51.5 | 85.5 (761) | - | 49.3 |
| fr | 81.0 (918) | - | 73.0 | 81.7 (918) | - | 53.7 | 81.5 (918) | - | 50.8 |
| ja | 76.9 (837) | - | 119.2 | 71.9 (837) | - | 119.3 | 75.6 (837) | - | 115.5 |
| ko | 53.8 (923) | - | 109.1 | 50.7 (923) | - | 94.3 | 51.1 (923) | - | 95.4 |
| pt | 82.7 (1735) | - | 13.0 | 83.3 (1735) | - | 11.0 | 84.9 (1735) | - | 11.0 |
| ru | 77.0 (1102) | - | 19.8 | 77.9 (1102) | - | 17.9 | 78.3 (1102) | - | 17.5 |
| vi | 56.5 (1097) | 62.3 (945) | 33.8 | 58.9 (1097) | 63.6 (945) | 23.3 | 59.4 (1097) | 65.2 (945) | 25.9 |
| zh | 82.3 (1484) | - | 62.1 | 80.9 (1484) | - | 60.3 | 82.2 (1484) | - | 58.3 |
| phoner | 10.4 (318) | 62.3 (945) | 23.4 | 17.6 (318) | 63.6 (945) | 14.4 | 19.5 (318) | 65.2 (945) | 16.7 |
| uner-bosque | 87.6 (442) | - | 2.2 | 88.0 (442) | - | 1.7 | 89.8 (442) | - | 1.9 |
| uner-ewt | 76.1 (791) | - | 18.5 | 77.9 (791) | - | 17.7 | 79.4 (791) | - | 18.2 |
| uner-gsdsimp | 85.4 (205) | - | 12.2 | 82.4 (205) | - | 10.0 | 83.9 (205) | - | 11.9 |

**Synthetic eval**, entity recall in % (today = today's label map + regex; ft4, ft5 = every category, gates, regex):

| Group | Model | Passwords | Cards | IDs | Birth dates | Emails | Phones | Names | Addresses | FP/1k |
|---|---|---|---|---|---|---|---|---|---|---|
| ALL | today | 78.9 | 84.5 | 51.9 | 82.5 | 91.6 | 72.0 | 78.1 | 86.3 | 64.4 |
| ALL | ft4 | 98.7 | 85.5 | 87.3 | 90.7 | 99.1 | 88.3 | 99.8 | 99.8 | 36.4 |
| ALL | ft5 | 98.3 | 85.5 | 87.3 | 90.7 | 99.1 | 88.3 | 99.7 | 99.8 | 36.3 |
| de | today | 87.0 | 82.7 | 57.4 | 87.5 | 90.4 | 92.6 | 79.6 | 92.9 | 44.5 |
| de | ft4 | 100.0 | 82.7 | 73.0 | 95.0 | 99.1 | 93.7 | 99.6 | 99.7 | 31.3 |
| de | ft5 | 100.0 | 82.7 | 73.0 | 95.0 | 99.1 | 93.7 | 99.5 | 99.8 | 32.0 |
| en | today | 41.4 | 87.0 | 88.8 | 77.5 | 92.6 | 33.8 | 85.8 | 96.3 | 44.5 |
| en | ft4 | 91.9 | 88.9 | 92.1 | 87.5 | 99.1 | 84.1 | 99.9 | 99.9 | 35.2 |
| en | ft5 | 88.3 | 88.9 | 92.1 | 87.5 | 99.1 | 84.1 | 99.8 | 100.0 | 35.1 |
| es | today | 91.9 | 78.3 | 78.6 | 93.6 | 89.3 | 93.7 | 77.9 | 91.9 | 61.6 |
| es | ft4 | 99.2 | 78.3 | 93.2 | 97.9 | 99.1 | 94.4 | 99.8 | 100.0 | 35.3 |
| es | ft5 | 99.2 | 78.3 | 92.9 | 97.9 | 99.1 | 94.4 | 99.6 | 99.9 | 35.9 |
| fr | today | 77.4 | 81.8 | 28.7 | 80.8 | 91.8 | 89.6 | 79.3 | 90.9 | 53.8 |
| fr | ft4 | 99.2 | 83.6 | 79.0 | 94.2 | 99.1 | 90.3 | 99.7 | 99.7 | 35.0 |
| fr | ft5 | 99.2 | 83.6 | 79.3 | 94.2 | 99.1 | 90.3 | 99.5 | 99.6 | 33.9 |
| ja | today | 77.5 | 76.6 | 37.0 | 89.4 | 90.8 | 73.2 | 90.1 | 69.5 | 52.6 |
| ja | ft4 | 100.0 | 83.0 | 91.1 | 91.5 | 98.2 | 99.0 | 100.0 | 99.5 | 25.9 |
| ja | ft5 | 100.0 | 83.0 | 91.1 | 91.5 | 98.2 | 99.0 | 100.0 | 99.5 | 26.0 |
| ko | today | 98.1 | 87.8 | 57.9 | 84.6 | 91.8 | 95.8 | 85.4 | 94.6 | 45.3 |
| ko | ft4 | 100.0 | 87.8 | 92.0 | 84.6 | 99.4 | 99.5 | 99.9 | 99.9 | 25.3 |
| ko | ft5 | 100.0 | 87.8 | 92.2 | 84.6 | 99.4 | 99.5 | 99.7 | 100.0 | 23.4 |
| pt | today | 94.5 | 89.4 | 41.0 | 77.1 | 91.2 | 59.8 | 81.8 | 90.2 | 80.8 |
| pt | ft4 | 100.0 | 89.4 | 93.9 | 91.7 | 99.1 | 60.7 | 99.7 | 99.7 | 38.7 |
| pt | ft5 | 100.0 | 89.4 | 93.6 | 91.7 | 99.1 | 60.7 | 99.7 | 99.7 | 38.9 |
| ru | today | 94.5 | 89.7 | 29.8 | 76.6 | 94.0 | 60.9 | 80.3 | 91.5 | 51.6 |
| ru | ft4 | 99.2 | 89.7 | 75.9 | 85.1 | 99.0 | 66.9 | 99.9 | 99.9 | 43.8 |
| ru | ft5 | 100.0 | 89.7 | 75.9 | 85.1 | 99.0 | 66.9 | 99.8 | 99.9 | 45.9 |
| vi | today | 26.4 | 87.5 | 55.1 | 66.7 | 91.2 | 97.0 | 32.3 | 53.5 | 137.1 |
| vi | ft4 | 97.6 | 87.5 | 90.8 | 88.2 | 99.4 | 98.6 | 99.7 | 99.8 | 45.8 |
| vi | ft5 | 96.0 | 87.5 | 90.8 | 88.2 | 99.4 | 98.6 | 99.8 | 99.2 | 44.3 |
| zh | today | 100.0 | 84.6 | 43.0 | 91.8 | 92.9 | 28.1 | 87.5 | 95.0 | 50.4 |
| zh | ft4 | 100.0 | 84.6 | 92.3 | 91.8 | 99.7 | 97.4 | 99.8 | 100.0 | 42.3 |
| zh | ft5 | 100.0 | 84.6 | 92.3 | 91.8 | 99.7 | 97.6 | 99.9 | 99.9 | 39.8 |

**Ordinary text without gold**, painted non-space chars per 1k. As expected, ft5 paints more here, because Tatoeba's own names (Tom, Mary, トム…) are now redacted on purpose:

| Model | ALL | vi | en | de | fr | es | pt | ru | ja | zh | ko |
|---|---|---|---|---|---|---|---|---|---|---|---|
| today | 35.1 | 51.9 | 46.3 | 23.6 | 21.6 | 31.3 | 27.9 | 11.9 | 18.1 | 31.2 | 32.3 |
| ft4 | 34.2 | 49.9 | 46.1 | 24.2 | 21.7 | 30.3 | 28.2 | 12.0 | 17.8 | 30.2 | 28.6 |
| ft5 | 36.6 | 51.9 | 46.8 | 26.7 | 22.0 | 31.5 | 29.5 | 15.4 | 21.7 | 37.9 | 37.2 |

**Gates against today.** Synthetic eval: no recall drop and no FP rise in any language, context or noise group (ft4 had one FP rise, on shipping screens). Real labelled set: 14 small fails (ft4 19, ft2 35). Names: Korean 53.8 → 51.1, Japanese 76.9 → 75.6, Chinese 82.3 → 82.2, Chinese GSDSIMP 85.4 → 83.9, Chinese PUD 84.1 → 83.3. FP: Japanese and Chinese against today's two-category map (106.1 → 115.5, 58.0 → 58.3), but lower than the shipped model with every category mapped (119.2 → 115.5, 62.1 → 58.3).

**Verdict: ft5 ships.** It is the first fine-tune that finds more real names than today overall (77.3 → 78.2), with gains in Vietnamese (56.5 → 59.4; news initials 10.4 → 19.5; news addresses 62.3 → 65.2), English (web and email text 76.1 → 79.4), German, Spanish, French, Portuguese and Russian. It recovers most of ft4's Japanese loss (71.9 → 75.6) and Chinese (80.9 → 82.2), and cuts wrong paint on real text from 30.3 to 26.3 per 1k. Synthetic recall stays at ft4's level (names 99.7, addresses 99.8, passwords 98.3).

ft5 export (`model.onnx` 138,730,912 bytes, SHA-256 `9a29e1211217c49ad32519e1fc043813d4d273211de0b56c0d796877d467c8c3`, unchanged `tokenizer.json`, `config.json`, `LICENSE`, and `manifest.json` with that hash and the [Worker and agent change for all redaction categories](#worker-and-agent-change-for-all-redaction-categories) label map, IBAN → `iban`). Scripts in `scripts\` (`realsub.py`, `train5.py` added), raw results in `results\`. Reproduce: `realsub.py sub_train.jsonl 2500`, then `TRAINER=train5.py TRAIN=train_all3.jsonl EVAL=eval2.jsonl REPLAY=replay2_train.jsonl REVAL=replay2_eval.jsonl GOLD=realgold2.jsonl run_ft.sh ft5 --steps 3000 --lr 5e-5 --rbs 12 --kd 2 --sub sub_train.jsonl --sbs 8`.

### INT8 mixed variant of ft5 (2026-12-05; ships alongside ft5)

`scripts\quant.py` folds the fp16 MatMul weights to fp32 and runs ONNX Runtime dynamic quantisation (per-channel INT8 weights, uint8 activations computed at run time) on chosen MatMuls; the rest go back to fp16 + Cast as shipped. The INT8 embedding is untouched. `scripts\qbench.py` measures CPU speed (4 threads, 300 real documents, 94 tokens on average) and label agreement with ft5.

| Variant | Size (bytes) | ms/doc | Speed-up | Token argmax agree | Entity-token agree |
|---|---|---|---|---|---|
| ft5 (fp16 weights, fp32 compute) | 138,730,912 | 21.2 | 1.00× | 100% | 100% |
| every MatMul INT8 | 108,233,639 | 13.6 | 1.56× | 96.1% | 83.5% |
| MLP only INT8 | 117,686,465 | 15.8 | 1.30× | 96.4% | 84.6% |
| attention only INT8 | 129,392,012 | 18.6 | 1.10× | 99.3% | 97.1% |
| **all but MLP output projection INT8 (mix)** | 115,438,844 | 15.1 | 1.36× | 99.1% | 96.2% |

The MLP output projection carries large activation outliers; quantising its input to uint8 is what costs accuracy (all-INT8 drops real names 78.2 → 75.6 and Vietnamese news addresses 65.2 → 46.2). The mix keeps those 16 projections and the classifier head in fp16.

Mix vs ft5: real labelled set names 78.3 (78.2), Vietnamese news addresses 65.4 (65.2), FP 26.2 (26.3) per 1k; synthetic eval names 99.7, addresses 99.7, passwords 98.5, others equal, FP 36.2 (36.3). Per group the differences are noise-sized (769 synthetic groups: −3.5 to +4.3 points, 5 groups worse by more than 1 point, all small groups). Gates against today: synthetic 0 fails, real labelled set 13 fails (ft5 14).

Graph: standard ONNX ops only (`DynamicQuantizeLinear`, `MatMulInteger`, opset 18, no `com.microsoft` ops), same inputs, outputs and labels. Export (`model.onnx` SHA-256 `a56c606cc5be3f53a1198662719b3293dfa09023edd59e68e0258f10dfde3932`, manifest with that hash and the full label map; tokenizer, config, LICENSE as ft5). Not tested inside the worker yet.
