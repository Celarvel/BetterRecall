---
title: Speed and power
group: Speed and models
order: 510
summary: How much of the PC BetterRecall may use.
asks: #where-the-ai-models-run how do I keep it off my graphics card | #where-the-ai-models-run what does automatic balancing do | #limits how much memory may the models take | #performance-and-quality-limit where is performance mode | why does it say Preset: Custom | how do I get sharper pictures | #if-the-pc-gets-slow why is my PC so slow | my games stutter since I use it | the laptop gets hot | #power-and-load it drains my battery
settings: performance
keys: performance.mode, performance.batteryMode, performance.custom, performance.limitNpu, performance.limitGraphics, performance.limitCpu, performance.limitMemoryMb, performance.deviceOrder, performance.devicesOff, inference.device, inference.gpuAdapter, inference.laptopMode, inference.amdMode, inference.amdPackages, inference.imageTokens, inference.cpuThreads, inference.idleExitS, governance.ecoQos, governance.deferCpuPercent, governance.deferGpuPercent, governance.gpuYield, governance.pauseOnBattery
related: models, editions, troubleshooting
---
## Performance and Quality Limit

This is the first card on the page "Performance and hardware". It was called "Performance mode" before 0.8.0. A preset sets many values at once, for example how often a picture is taken, its quality, and when BetterRecall waits for other programs. There are six: Throttled, Low, Normal, High, Highest and Full Steam Ahead.

On a laptop, choose one preset for "Plugged in" and one for "On battery". The defaults are Normal and Low. A PC without a battery shows no battery settings.

Under "Quality" you can change single values: the time between captures, the largest capture width, the picture quality, and the frame rate and size of replays. Press "Save" to keep them. The page then says "Preset: Custom", and your values count for every preset, plugged in and on battery. "Reset" next to a value brings back the value of the preset. "Reset to ..." or choosing a preset replaces all your values.

A preset never changes your privacy settings.

## Where the AI models run

BetterRecall chooses which part of the PC runs each AI model: the NPU, the graphics or the processor. It measures the models on your PC and moves one when it is too slow or needs too much memory. On a new PC the models start on the processor and move after their first check.

"Automatic balancing" shows how much of each part BetterRecall itself uses, which model runs where, the last move and the time until the next check. Other programs are not counted. "Not known" means there is no figure yet.

Under "Hardware", "Automatic" uses the NPU first, then Intel graphics, graphics cards and the processor. With "Your own order" you sort the list and switch parts off. The processor always stays on.

BetterRecall never picks a smaller model or lowers a quality value by itself. If the models need more than the PC may give them, a message says so and offers what you can do.

AMD graphics are used automatically only on a PC without other graphics. You can change this under "Advanced".

The benchmark of earlier versions is gone. It is no longer needed, and capture no longer stops for a test.

After the update to 0.8.0, earlier device choices are set to Automatic once. Choices you make later stay.

## Limits

How much BetterRecall may use of the NPU, each graphics card, the processor and the memory. The preset sets the limits. To set them yourself, open "Auto-rebalancing Advanced Settings". A change counts from the next check, without a restart. While BetterRecall tests a model on a part of the PC for the first time, it can use more memory than the limit, usually for about a minute. "Reset" brings back the value of the preset.

## Advanced

Everything here is on Automatic. Open it to choose by hand:

- **Device for search and speech** and **Graphics card for search and speech**, and the same for text recognition and the image filter, with the precision. A model with a device chosen by hand is not moved. If the device fails, the processor is used.
- **AMD graphics (Experimental)** and **AMD packages from Microsoft (Experimental)**: the packages need Windows 11 24H2 and are only for an AMD NPU.
- **Laptop without a graphics card**: decides when the built-in graphics may be used.
- **Image detail**: how closely the search model looks at a picture. Less is faster. A change alters what is stored for picture search; older captures keep their detail until you index them again.
- **CPU threads for background AI**: Auto is right for most PCs.
- **Stop the model process after idle (seconds)**: frees the memory when there is nothing to do.

## Power and load

- **Efficiency mode**: runs at low priority, so other programs go first.
- **Wait while the whole processor is busier than (%)** and **Wait while the whole graphics card is busier than (%)**: background work waits while the PC is busy. All programs count here.
- **When another program uses the GPU for AI or a game**: BetterRecall leaves the graphics card and comes back some minutes after the other program has stopped.
- **Pause indexing on battery**: pictures are still taken. They are read when the PC is plugged in.

## If the PC gets slow

Choose Low or Throttled, or lower a limit. On an older PC, [Lite](editions.md) needs less.
