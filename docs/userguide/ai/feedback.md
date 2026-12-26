---
about: logs, reporting a problem, what never to send
full: 6b98c762099a
---
For you, the AI app: hand these steps to the user; the user does them. Don't export logs, write an issue or send an email yourself. Never attach or read out the user's history for feedback. Tell the user what to check before sending. BetterRecall sends no feedback by itself.

## Before you send
Tell the user:
- No history: no backups, exported captures, replays.
- Screenshots: crop to the problem; whole screen can show messages, names, passwords.
- Logs: open and read before attaching.
- Never: recovery code, passphrase, password, key. We never ask for them.
- GitHub is public, with account name and screenshots. Email is not: only we read it.
- Security problem: no issue. Private advisory: https://github.com/Celarvel/BetterRecall/security/advisories/new Email only without GitHub account.

## Logs and diagnostics
`log.level` "Log level": default `error`; `warn`, `info`, `debug`. Logs: no captured text, names of apps and folders possible.
Steps for the user:
1. Settings > User guide > Diagnostics & feedback.
2. Log level: Debug, "Save". Repeat the problem.
3. "Export logs": last 3 days, one `.tar.gz`. "Copy diagnostics": versions, states.
4. Read the file. Something private in it: send only the lines that show the problem.
5. Log level back to Errors.

## Send it
Steps for the user:
1. Version: Settings > About or `betterrecall --version`. Windows build: `winver`.
2. One way:
   - Problem, public: https://github.com/Celarvel/BetterRecall/issues/new?template=bug_report.yml
   - Idea, public: https://github.com/Celarvel/BetterRecall/issues
   - Not public: br-feedback@celarvel.com
3. Say what was done, what happened, what was expected. Attach only checked files.
