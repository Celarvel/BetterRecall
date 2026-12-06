#!/bin/bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) BetterRecall contributors
# BetterRecall-NSFW-Filter-1.0 data + training chain (plan section 7.1). Waits for the fetches (Commons, Open Images, Openverse), labels
# with the teacher on the RX 6600 (DirectML), builds the composites, waits until the RTX 3050 has
# room (under 2 GB in use), then trains and exports. Logs to $D/chain.log.
# usage: bash train_chain.sh
D=J:/Agent/projects/nsfw-data; S=/e/BetterRecall/Scripts/nsfw
PT=J:/Agent/cache/nsfw-train/venv-cu/Scripts/python.exe;  # CUDA torch (cu130) PD=K:/cache/dml-bench/venv/Scripts/python.exe
DS=J:/Agent/cache/nsfw-train/ds; RUNS=$D/runs  # on J: because K: (50 GB, shared) ran out of space
log() { echo "$(date '+%F %T') $*"; }
running() { powershell -NoProfile -c "@(Get-CimInstance Win32_Process | ? { \$_.Name -eq 'python.exe' -and \$_.CommandLine -like '*$1*' }).Count"; }
cd $S
log "wait for fetches"
while [ "$(running fetch_train_commons)" != "0" ] || [ "$(running fetch_openimages)" != "0" ] || [ "$(running fetch_openverse)" != "0" ]; do sleep 120; done
log "fetches done: commons $(($(wc -l < $D/commons/manifest.csv) - 1)), openimages $(ls $D/openimages/img | wc -l), openverse $(($(wc -l < $D/openverse/manifest.csv) - 1))"
$PD -I -X utf8 teacher_boxes.py $D/weights/640m.onnx $D/labels_oi.jsonl $D/openimages/img --device dml | tail -1
$PD -I -X utf8 teacher_boxes.py $D/weights/640m.onnx $D/labels_commons.jsonl $D/commons/explicit $D/commons/suggestive --device dml --tiles | tail -1
$PD -I -X utf8 teacher_boxes.py $D/weights/640m.onnx $D/labels_openverse.jsonl $D/openverse/explicit $D/openverse/suggestive --device dml --tiles | tail -1
$PD -I -X utf8 teacher_boxes.py $D/weights/640m.onnx $D/labels_commons_safe.jsonl $D/commons/safe_people --device dml | tail -1
$PD -I -X utf8 teacher_boxes.py $D/weights/640m.onnx $D/labels_drawn_safe.jsonl $D/train/drawn_safe --device dml | tail -1
log "teacher done"
rm -rf $DS
$PT -I -X utf8 build_composites.py $DS $D/bgs J:/Agent/projects/nsfw-eval \
  $D/labels_user.jsonl $D/labels_commons.jsonl $D/labels_commons_safe.jsonl $D/labels_oi.jsonl $D/labels_drawn_safe.jsonl $D/labels_openverse.jsonl --workers 6 || { log "BUILD_FAIL"; exit 1; }
log "composites: train $(ls $DS/images/train | wc -l), val $(ls $DS/images/val | wc -l)"
log "wait for the RTX 3050 to have room (under 2 GB in use)"
while [ "$(nvidia-smi --query-gpu=memory.used --format=csv,noheader,nounits | head -1)" -gt 2048 ]; do sleep 120; done
log "GPU free, training"
$PT -I -X utf8 train_detector.py $DS/data.yaml $D/weights/320n.pt $RUNS --epochs 80 --batch 32 --name ft1 > $D/train_ft1.log 2>&1
log "TRAIN_EXIT $?"
