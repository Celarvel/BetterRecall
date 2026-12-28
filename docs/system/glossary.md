# Glossary

This page explains the words that the pages in this folder use.

| Word | Meaning |
|---|---|
| Agent | The background program that captures, stores and answers. See [agent and worker](agent-and-worker.md) |
| AI accelerator, NPU | A chip for AI models that uses little power |
| Audit log | List of who read or deleted what, stored encrypted |
| Backlog | Captures that wait for their search vector |
| Bypass permissions | Time in which BetterRecall does not ask for certain approvals (0.8.0) |
| Capture | One stored moment: an image with text and title, or a piece of speech |
| Caller | A program that sends a request to BetterRecall |
| Data folder | `%LOCALAPPDATA%\BetterRecall` or the folder in `BETTERRECALL_HOME` |
| Data key | The key from which all encryption keys are derived. See [lock and keys](lock-and-keys.md) |
| Desktop Duplication | Windows function to copy the screen |
| Developer Mode | Switches protections off for tests. See [Developer Mode](developer-mode.md) |
| Edition | Full or Lite |
| Embedding, search vector | List of numbers that stands for the meaning of a text or image |
| Emergency update | Update that is marked as urgent with a signed file (0.7.1) |
| Exclusion | Program, folder or window title that is never recorded |
| Explicit-image filter | Models that keep explicit images out of the history. In code: NSFW |
| Fail closed | If a check cannot run, the result is "no" |
| Fallback | A replacement that runs when a part fails |
| Fence | Time range or app that was just deleted. Late captures for it are refused |
| Identity check, presence | Windows Hello or the password, at most 60 seconds ago |
| Index version | Number of the search model generation of a history (0.8.0) |
| Integrity check | Comparison of the program files with the signed list. See [integrity and signing](integrity-and-signing.md) |
| Keyframe | The stored image of a capture |
| Lane | A line of work that runs beside others in the worker |
| Local AI | A language model on the user's PC, for example with Ollama |
| Localhost API | HTTP server that only programs on the same PC can reach |
| MCP | Model Context Protocol, the way AI clients use tools |
| Metered connection | Internet connection that Windows treats as costly |
| NER | Model that finds names and addresses in text |
| No-network guarantee | Shown in the app while no function that is turned on can send captured data out of the PC |
| OCR, text recognition | Reading text from an image |
| OS Integrity | Checks for changes in Windows itself |
| Panic key | Shortcut that locks at once and deletes the last minutes with a second press |
| Performance and Quality Limit | Six presets that limit processor and graphics use and set the capture quality. Called "Performance mode" before 0.8.0 |
| Pipe | Connection between two programs on the same PC |
| Powerful rule | A Recall Gate rule that can run programs, write files or send data. Needs an identity check |
| Purge | Delete captures |
| Recall Gate | Rules that react to events. See [Recall Gate](recall-gate.md) |
| Redaction | Covering private values in image and text before they are stored |
| Relay | Small program that AI clients start. It starts the MCP server |
| Replay | Video of the last minutes |
| Ring | Memory of fixed length in which new video replaces the oldest |
| Root key, release key | Root keys sign the list of release keys. Release keys sign releases. See [key trust](key-trust.md) |
| Smart capture | Choice of images by how much changed |
| Taint | Mark on data in a rule that came from outside |
| Thinning | Deleting the captures with little change from older days |
| Worker | Helper process that runs the AI models |
