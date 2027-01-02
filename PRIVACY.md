# Privacy policy

This policy covers BetterRecall, the Windows program in this repository, published by Celarvel. It describes version 0.7.1, the current release, and was last changed on 2 January 2027.

## In short

**We do not collect any user data.** Your history stays on your PC. There is no account, no telemetry, no advertising and no crash reporting, and Celarvel has no server that your screens, sound or searches could go to. This page only lists the connections BetterRecall makes, and why.

## What stays on your PC

Screens, recognised text, speech transcripts, replays, search words and chats are stored in your Windows user folder, encrypted. Settings and logs are stored there too. You can delete parts of the history or all of it in the app, and Setup asks when you uninstall whether the history goes too. The [user guide](docs/user-guide.md#privacy-controls) explains what is captured and how to leave things out.

## What BetterRecall connects to by itself

| Service | Why | How to stop it |
|---|---|---|
| GitHub | Looks for a new version every 4 hours and downloads it. An update that repairs a critical problem is installed at once | Turn off automatic updates on the first-run pages or in Settings. Then it looks only when you ask |
| Hugging Face | Downloads the AI models | Choose to get the models later in Setup. Models you left for later or removed are not fetched. If a set is installed, its missing files are |
| Microsoft | Only with the experimental AMD support, which is off by default: Windows may download AMD packages | Leave AMD support off |

As with any download, these services see your IP address and which file is asked for. BetterRecall sends them nothing from your history. Their own policies apply: [GitHub](https://docs.github.com/en/site-policy/privacy-policies/github-general-privacy-statement), [Hugging Face](https://huggingface.co/privacy), [Microsoft](https://privacy.microsoft.com/privacystatement).

Apart from Setup, where you choose the models yourself, BetterRecall waits with these connections until you have agreed to capture and finished the first-run pages, or until a day after you agreed.

## What is sent only when you set it up

- **AI Features.** Off by default. You choose the provider: Google, Anthropic, a service that works like OpenAI's, or a model on your own PC. Describe sends one image after you have seen it and clicked Send. AI Ask shows which captures a chat would send and sends them only after you allow it. What the provider does with the data is up to its own policy, so read it first.
- **Recall Gate.** Off by default. It runs rules that you write or import. They can call web addresses, webhooks and Home Assistant, and send screenshots if you allow that.
- **AI apps on your PC.** Off by default. Apps that you connect through MCP can search your history and, if you allow it, get pictures. Such an app may send what it gets to its own provider.

Bypass Permissions, off by default, skips these questions for text in AI Ask and for AI apps connected through MCP. Pictures in AI Ask still ask.

## Links and feedback

Links to the website, GitHub or the changelog open in your browser. Feedback goes out only when you write and send it yourself.

## Changes and questions

Changes to this policy are made in this file, so its history is public. Questions: br-feedback@celarvel.com.
