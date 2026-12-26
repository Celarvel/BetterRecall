---
title: OS Integrity
group: Privacy and security
order: 300
summary: Check Windows for common backdoors and weak settings.
asks: has my PC been hacked | is there a virus or a backdoor in my Windows | it says Remote Desktop is on, is that bad | what do these findings mean
settings: osIntegrity
keys: security.osIntegrity
related: security, network
---
The lock of BetterRecall is only as good as the Windows below it. **Check Windows for backdoors** looks for signs that another person or program could get into this PC. It is off by default.

It checks a fixed list of places: programs and services that start with Windows, scheduled tasks, tools on the sign-in screen, the settings of Microsoft Defender, the firewall, Remote Desktop, Secure Boot and a few more. It does not scan your files, so it does not replace a virus scanner.

The check runs when BetterRecall starts and once a day. It needs no administrator rights and no internet.

## Findings

Each finding says what it means and what you can do. BetterRecall changes nothing in Windows, and a finding does not lock BetterRecall or stop capture. If you made the change yourself, select Ignore. "Not checked" means that BetterRecall could not read that place.
