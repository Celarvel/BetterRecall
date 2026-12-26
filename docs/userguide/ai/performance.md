---
about: modes, devices, battery, load
full: 35595bee308a
---
Settings > Inference & Performance.

## Performance mode
Throttled, Low, Normal, High, Highest, Full Steam Ahead. Sets many values: capture rate, quality, when to wait.
- `performance.mode` plugged in: default `normal`.
- `performance.batteryMode` on battery: default `low`.
- `performance.custom`: values you changed, default empty; they win over the mode, page offers reset.

Never changes privacy settings.

## Processor and graphics
- `inference.device` "Device": `auto` (default: NPU, then processor), `npu`, `gpu`, `cpu`. Graphics card only if chosen.
- `inference.gpuAdapter` "Graphics card": with `gpu`. Default `auto`.
- `inference.laptopMode` "Laptop without a graphics card": `npuElseCpu` (default), `igpuOnAcOnly`, `npuElseWindowsOcr`.
- `inference.amdExperimental` "AMD NPU and GPU (Experimental)": default off. Windows 11 24H2. Untested on AMD hardware. May download packages from Microsoft.
- `inference.modelDir` "Model folder": default empty = data folder.
- `inference.imageTokens` "Image detail": 0 = automatic (default), 70 fastest, 140, 280 most detail.
- `inference.cpuThreads` "CPU threads for background AI": 0 = auto (default), 1 to 64.
- `inference.idleExitS` "Stop the model process after idle (seconds)": default 120, 10 to 3600. Frees memory.

## Power and load
- `governance.ecoQos` "Efficiency mode": default on, low priority.
- `governance.deferCpuPercent` "Wait while CPU load is above (%)": default 70, 10 to 100.
- `governance.deferGpuPercent` "Wait while GPU load is above (%)": default 60, 10 to 100.
- `governance.gpuYield` "When another program uses the GPU for AI or a game": `cpu` (default, move to NPU or CPU), `pause` (move, pause indexing), `off`. Returns some minutes after.
- `governance.pauseOnBattery` "Pause indexing on battery": default on. Pictures still taken, read when plugged in.

## If the PC gets slow
Mode Low or Throttled, or run benchmark. Older PC: Lite.
