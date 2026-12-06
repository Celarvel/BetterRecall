# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) BetterRecall contributors
# Fine-tune NudeNet 320n (YOLOv8n, AGPL-3.0) on the screen composites from build_composites.py, then
# export ONNX in the worker's format (input "images" [1,3,640,640], output [1,22,8400], no NMS).
# Composites are already letterboxed to 640 like the worker, so mosaic/mixup are off and geometric
# augmentation is light. Run only when the RTX 3050 is free. Each data-loader worker holds 1-1.6 GB of host RAM
# (train and val loaders each spawn them), so 4 workers took the host past 75%; 2 is the default.
# usage: python -I -X utf8 train_detector.py <data.yaml> <320n.pt> <runs_dir> [--epochs 80] [--batch 32] [--name ft1] [--device 0|cpu] [--workers 2] [--resume]
import sys
from pathlib import Path
from ultralytics import YOLO


def main():
    a = sys.argv[1:]; opt = lambda k, d: type(d)(a[a.index(k) + 1]) if k in a else d
    data, base, runs = a[0], a[1], Path(a[2])
    name = opt("--name", "ft1")
    if "--resume" in a:
        YOLO(str(runs / name / "weights" / "last.pt")).train(resume=True, workers=opt("--workers", 2), batch=opt("--batch", 32))
    else:
        YOLO(base).train(
            data=data, imgsz=640, epochs=opt("--epochs", 80), batch=opt("--batch", 32), device=opt("--device", "0"), workers=opt("--workers", 2),
            project=str(runs), name=name, exist_ok=True, optimizer="SGD", lr0=0.01, lrf=0.05, cos_lr=True,
            momentum=0.937, weight_decay=5e-4, warmup_epochs=2, patience=20, seed=1, deterministic=False,
            mosaic=0.0, mixup=0.0, copy_paste=0.0, close_mosaic=0, rect=False,
            degrees=0.0, translate=0.05, scale=0.2, shear=0.0, perspective=0.0, fliplr=0.5, flipud=0.0,
            hsv_h=0.015, hsv_s=0.5, hsv_v=0.3, erasing=0.0, amp=True, cache=False, plots=True, val=True)
    best = runs / name / "weights" / "best.pt"
    m = YOLO(str(best))
    onnx = m.export(format="onnx", imgsz=640, opset=17, simplify=True, dynamic=False, half=False, nms=False)
    print("exported", onnx)


if __name__ == "__main__":
    main()
