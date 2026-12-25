---
title: Diagnostics & feedback
group: Problems and updates
order: 815
summary: Save logs, report a problem or send an idea, and what to leave out.
asks: it crashed, who do I tell | #logs-and-diagnostics where are the log files | I found a bug | how do I contact the makers | I have an idea for a new feature
settings: log, feedback
keys: log.level
related: troubleshooting
---
We read all feedback. BetterRecall never sends any by itself.

## Before you send

- **Don't send your history.** No backups, exported captures or replays. We never need them.
- **Crop every screenshot.** Crop it to the part that shows the problem. A picture of the whole screen can show messages, names and passwords. Cover what is private, or leave the picture out.
- **Read logs before you attach them.** "Export logs" makes one `.tar.gz` file that you can open and check.
- **Never send** your recovery code, a passphrase, a password or a key. We will never ask for them.
- **GitHub is public.** Everybody can read what you write there, with your account name, and see the screenshots. **Email is not.** Only we read it.
- **Found a security problem?** Don't post it as an issue. Report it privately with a [security advisory](https://github.com/Celarvel/BetterRecall/security/advisories/new). Use email for it only if you have no GitHub account.

## Logs and diagnostics

**Log level** sets how much BetterRecall writes into its logs. The default is Errors. Before you repeat a problem, set it to Debug and save. Set it back afterwards.

"Export logs" saves the logs of the last 3 days in one file, with the versions and states that "Copy diagnostics" copies. Neither has your captured text. Logs can have names of apps and folders.

<!-- controls: log-level, logs -->
1. In BetterRecall, open Settings > User guide > Diagnostics & feedback.
2. Under "Logs and diagnostics", set the log level to Debug and select "Save". Repeat the problem.
3. Select "Export logs" and choose where to save the file.
4. Open the file and read it. If something in it is private, send only the lines that show the problem.
5. Set the log level back to Errors.

## Send it

Say what you did, what happened and what you expected. "Report a problem" opens a form on GitHub. In BetterRecall it already has your version and Windows build, and nothing else.

<!-- controls: report-problem, github-issues, email -->
1. Look up your version with `betterrecall --version`, or in Settings > About. `winver` shows the Windows build.
2. Choose one way:
   - Problem, public: [Report a problem](https://github.com/Celarvel/BetterRecall/issues/new?template=bug_report.yml)
   - Idea or question, public: [GitHub issues](https://github.com/Celarvel/BetterRecall/issues)
   - Not public: [br-feedback@celarvel.com](mailto:br-feedback@celarvel.com)
3. Attach only what you have checked.
