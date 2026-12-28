---
about: modes, devices, battery, load
full: 828e92d8f1c2
---
Settings > Inference & Performance.

## Performance and Quality Limit
Was "Performance mode" before 0.8.0. Presets: Throttled, Low, Normal, High, Highest, Full Steam Ahead. Sets many values: capture rate, quality, when to wait.
- `performance.mode` plugged in: default `normal`.
- `performance.batteryMode` on battery: default `low`.
- `performance.custom`: values you changed, default empty; they win over the preset; page says "Preset: Custom". Row "Reset", "Reset to ..." or choosing a preset clears them.
- "Quality" on the page: `capture.intervalMs`, `capture.maxWidth`, `keyframes.quality`, `replay.fps`, `replay.scalePercent`.
- No battery in the PC: battery settings are hidden, their keys stay.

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
