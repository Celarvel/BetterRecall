#!/bin/bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) BetterRecall contributors
# NSFW head chain (plan section 7.2): waits for the embed_train.py shards, embeds the held-out set on the
# RTX 3050 (DirectML device 0, full speed), trains the head and scores it with both detectors. Logs to $D/head_chain.log.
# usage: bash head_chain.sh
D=J:/Agent/projects/nsfw-data; E=J:/Agent/projects/nsfw-eval; S=/e/BetterRecall/Scripts/nsfw
PT=K:/cache/nsfw-train/venv/Scripts/python.exe; PD=J:/Agent/cache/nsfw-train/venv-dml/Scripts/python.exe
log() { echo "$(date '+%F %T') $*"; }
running() { powershell -NoProfile -c "@(Get-CimInstance Win32_Process | ? { \$_.Name -eq 'python.exe' -and \$_.CommandLine -like '*$1*' }).Count"; }
cd $S
log "wait for embed_train"
while [ "$(running embed_train)" != "0" ]; do sleep 120; done
log "train vectors: $(ls $D/headvec/part_*.npz | wc -l) parts"
[ -f $D/eval/heldout140.npz ] || $PD -I -X utf8 embed_vectors.py $E $D/eval/heldout140.npz --provider dml --device 0 2>&1 | grep -v -i warn | tail -3
log "held-out vectors done"
$PT -I -X utf8 train_head.py $D/headvec $D/eval/heldout140.npz $D/head1 --fpr 0.01 \
  --det 320n=$D/eval/base320n_det.csv --det ft1=$D/eval/ft1_det.csv > $D/head1.log 2>&1
log "HEAD_EXIT $?"
