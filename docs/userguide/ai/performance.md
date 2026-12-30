---
about: modes, devices, battery, load
full: 5176af716165
---
Settings > Inference & Performance > Performance and hardware.

## Performance and Quality Limit
Was "Performance mode" before 0.8.0. Presets: Throttled, Low, Normal, High, Highest, Full Steam Ahead. Sets many values: capture rate, quality, when to wait.
- `performance.mode` plugged in: default `normal`.
- `performance.batteryMode` on battery: default `low`.
- `performance.custom`: values you changed, default empty; they win over the preset; page says "Preset: Custom". Row "Reset", "Reset to ..." or choosing a preset clears them.
- "Quality" on the page: `capture.intervalMs`, `capture.maxWidth`, `keyframes.quality`, `replay.fps`, `replay.scalePercent`.
- No battery in the PC: battery settings are hidden, their keys stay.

Never changes privacy settings.

## Where the AI models run
Automatic: agent measures each model on NPU, graphics, processor, moves one when too slow or too much memory. New PC: start on processor, move after first check. Never picks a smaller model or lowers quality; shortage = banner + notification.
- "Automatic balancing": own use per part, model places, last move, next check. Other programs not counted. "Not known" = no figure yet.
- `performance.deviceOrder` "Order of the hardware": empty (default) = NPU, Intel graphics, graphics cards, processor. "Your own order" sorts.
- `performance.devicesOff`: parts switched off, default empty. Processor always on.
- Benchmark of earlier versions: removed in 0.8.0, not needed, no capture pause for a test.
- Update to 0.8.0 sets old device choices to Automatic once; later choices stay.

## Limits
"Auto-rebalancing Advanced Settings", 0 = value of preset (default). From next check, no restart. Own values count as "Preset: Custom".
- `performance.limitNpu`: default 0. Percent of the NPU, 10 to 100, BetterRecall only.
- `performance.limitGraphics`: default 0. Percent of each graphics device, 10 to 100, BetterRecall only.
- `performance.limitCpu`: default 0. Percent of the processor, 10 to 100, BetterRecall only.
- `performance.limitMemoryMb`: default 0, memory of the model process, from 600 MB. A first test of a model on a device runs in its own process, not counted, about a minute.

## Advanced
By hand = model not moved. Device fails: processor.
- `inference.device` "Device for search and speech": `auto` (default), `npu`, `gpu`, `cpu`.
- `inference.gpuAdapter` "Graphics card for search and speech": with `gpu`. Default `auto`.
- `inference.laptopMode` "Laptop without a graphics card": `npuElseCpu` (default), `igpuOnAcOnly`, `npuElseWindowsOcr`.
- `inference.amdMode` "AMD graphics (Experimental)": `auto` (default, only if no other graphics; off after a fault), `on`, `off`.
- `inference.amdPackages` "AMD packages from Microsoft (Experimental)": default off. For AMD NPU, Windows 11 24H2, downloads from Microsoft.
- `inference.imageTokens` "Image detail": 0 = automatic (default, 140), 70 fastest, 140, 280 most detail. Older captures keep their detail until reindexed.
- `inference.cpuThreads` "CPU threads for background AI": 0 = auto (default), 1 to 64.
- `inference.idleExitS` "Stop the model process after idle (seconds)": default 120, 10 to 3600. Frees memory.

## Power and load
- `governance.ecoQos` "Efficiency mode": default on, low priority.
- `governance.deferCpuPercent` "Wait while the whole processor is busier than (%)": default 70, 10 to 100. All programs.
- `governance.deferGpuPercent` "Wait while the whole graphics card is busier than (%)": default 60, 10 to 100.
- `governance.gpuYield` "When another program uses the GPU for AI or a game": `cpu` (default, move to NPU or CPU), `pause` (move, pause indexing), `off`. Returns some minutes after.
- `governance.pauseOnBattery` "Pause indexing on battery": default on. Pictures still taken, read when plugged in.

## If the PC gets slow
Preset Low or Throttled, or lower a limit. Older PC: Lite.
