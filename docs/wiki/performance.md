---
title: Speed and power
group: Speed and models
order: 510
summary: How much of the PC BetterRecall may use.
asks: #if-the-pc-gets-slow why is my PC so slow | my games stutter since I use it | the laptop gets hot | #power-and-load it drains my battery | it eats all my memory
settings: performance, inference, governance
keys: performance.mode, performance.batteryMode, performance.custom, inference.device, inference.gpuAdapter, inference.laptopMode, inference.amdExperimental, inference.modelDir, inference.imageTokens, inference.cpuThreads, inference.idleExitS, governance.ecoQos, governance.deferCpuPercent, governance.deferGpuPercent, governance.gpuYield, governance.pauseOnBattery
related: benchmark, models, editions, troubleshooting
---
## Performance mode

A mode sets many values at once, for example how often a picture is taken, its quality, and when BetterRecall waits for other programs. There are six: Throttled, Low, Normal, High, Highest and Full Steam Ahead. You choose one for "Plugged in" and one for "On battery". The defaults are Normal and Low.

If you change a value that belongs to the mode, your value wins, and the page offers to reset it. A mode never changes your privacy settings.

## Processor and graphics

- **Device**: Automatic uses the NPU when there is one, then the processor. A graphics card is used only when you choose it.
- **Graphics card**: which card to use when Device is "GPU".
- **Laptop without a graphics card**: decides when the built-in graphics may be used.
- **AMD NPU and GPU (Experimental)**: needs Windows 11 24H2. It has not been tested on AMD hardware. Windows may download AMD packages from Microsoft for it.
- **Model folder**: another place for the models. Empty means the normal data folder.
- **Image detail**: how closely the search model looks at a picture. Less is faster.
- **CPU threads for background AI**: Auto is right for most PCs.
- **Stop the model process after idle (seconds)**: frees the memory when there is nothing to do.

## Power and load

- **Efficiency mode**: runs at low priority, so other programs go first.
- **Wait while CPU load is above (%)** and **Wait while GPU load is above (%)**: background work waits while the PC is busy.
- **When another program uses the GPU for AI or a game**: BetterRecall leaves the graphics card and comes back some minutes after the other program has stopped.
- **Pause indexing on battery**: pictures are still taken. They are read when the PC is plugged in.

## If the PC gets slow

Choose Low or Throttled, or run the [benchmark](benchmark.md). On an older PC, [Lite](editions.md) needs less.
