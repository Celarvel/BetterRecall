---
title: Recall Gate
group: Recall Gate
order: 710
summary: Rules that do something when something happens on your PC.
asks: do something automatically when a word shows up on the screen | #rules-are-not-instant my rule starts too late | my rule does nothing | #rules-from-others is it safe to use a rule from the internet
pages: gate
settings: gate, gateRules
keys: gate.enabled, gate.protectSystem, gate.allowOutsideTrigger, gate.writeFolders, gate.watchFolders, gate.screenshotsOut, gate.screenshotsOutConfirm, gate.outsideClients, gate.outsideBlocked
related: gate-visual, gate-code, integrations, ai-features, programs
---
A rule has a trigger and steps. Triggers are for example a capture, text on the screen, an app that opens, a file, a clock time or the battery level. Steps can show a message, pause capture, run a program, write a file or call a web address.

**Recall Gate** is off by default. Turning it on shows what rules can do and asks for Windows Hello or your password. When it is off, no rule runs. Your rules are kept.

## Make a rule

Open the Recall Gate page and select "Open editor". The visual view shows a rule as a flow of steps. The code view shows the same rule as text. Each has its own guide: [Visual editor](gate-visual.md) and [Rules file](gate-code.md).

When you save a rule with powerful steps, such as programs, files, web requests or running while locked, BetterRecall lists what the rule may do and asks for Windows Hello or your password. If you confirmed in the last minute, you see only the list. A rule that is off is saved without a question; you are asked when you turn it on.

With AI Rule Assist you can describe a rule in your own words. You check the result and save it yourself.

## Rules are not instant

Rules that use text on the screen or speech start only after BetterRecall has read it. That takes seconds, or minutes when it is behind. The editor marks these triggers as "Delayed".

## Limits for rules

- **Block system changes**: on by default. Rules can't change the registry, Windows settings or BetterRecall settings, and programs run with low rights.
- **Folders rules can write to** and **Folders rules can watch**: the folders for the steps that write a file and the triggers that watch one.
- **Websites rules can call** (Settings > Integrations): the addresses for the steps that call a web address. Other addresses are refused. Addresses on this PC always work. Everything else also needs **HTTP to other hosts** in [Integrations](integrations.md).

These lists hold only for those steps. A rule that runs PowerShell or a program is not bound by them: that program can reach any website. With "Block system changes" off it can also write to any folder of yours.

## Screenshots

**Let rules send screenshots** is off by default. When it is on, **Ask before each screenshot is sent** shows the picture and where it goes. Without an answer in 60 seconds it is not sent. Excluded apps, private windows and explicit images are never sent.

## Other programs

**Let other programs run rules** lets scripts start a rule, but only rules that allow it. BetterRecall asks the first time and pins the program, so a changed script asks again. The settings page lists allowed and blocked programs and the last calls.

## Rules from others

Import only rules that you understand. The import shows what each rule can do before it is saved.

When a rules file is changed outside BetterRecall, it is not loaded until you have looked at it.
