# BetterRecall 0.7.2-beta

An update with critical fixes only. Copies of 0.7.1 install it at once instead of waiting until the PC is idle. Settings, rules and history are kept.

## Critical fixes

- **other-critical** Programs with long lists, such as Process Lasso, stopped responding for seconds while BetterRecall looked for password fields in them. The search now leaves those lists out, and it gives up on a window that does not answer.
- **privacy** The picture filter blocked nothing when its smaller model ran on the NPU. The NPU now only gets a version that works there. BetterRecall downloads it if it is missing and uses another device until then.
- **privacy** When screenshots were paused automatically, one picture from the pause could still be saved.
- **security** Making or removing a recovery code now asks for Windows Hello or the unlock password.
- **security** The question before you save a Recall Gate rule now shows everything the rule passes to a program.
