---
title: Speed and power
group: Speed and models
order: 510
summary: How much of the PC BetterRecall may use.
asks: #performance-and-quality-limit where is performance mode | why does it say Preset: Custom | how do I get sharper pictures | #if-the-pc-gets-slow why is my PC so slow | my games stutter since I use it | the laptop gets hot | #power-and-load it drains my battery | it eats all my memory
settings: performance, inference, governance
keys: performance.mode, performance.batteryMode, performance.custom, inference.device, inference.gpuAdapter, inference.laptopMode, inference.amdExperimental, inference.modelDir, inference.imageTokens, inference.cpuThreads, inference.idleExitS, governance.ecoQos, governance.deferCpuPercent, governance.deferGpuPercent, governance.gpuYield, governance.pauseOnBattery
related: benchmark, models, editions, troubleshooting
---
## Performance and Quality Limit

This page was called "Performance mode" before 0.8.0. A preset sets many values at once, for example how often a picture is taken, its quality, and when BetterRecall waits for other programs. There are six: Throttled, Low, Normal, High, Highest and Full Steam Ahead.

On a laptop, choose one preset for "Plugged in" and one for "On battery". The defaults are Normal and Low. A PC without a battery shows no battery settings.

Under "Quality" you can change single values: the time between captures, the largest capture width, the picture quality, and the frame rate and size of replays. Press "Save" to keep them. The page then says "Preset: Custom", and your values count for every preset, plugged in and on battery. "Reset" next to a value brings back the value of the preset. "Reset to ..." or choosing a preset replaces all your values.

A preset never changes your privacy settings.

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
