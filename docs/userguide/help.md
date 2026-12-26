---
title: Using this guide
group: Problems and updates
order: 840
summary: How to find something in the user guide.
asks: how do I use this help | read the guide without internet | open the manual on the command line | what does Learn more do
pages: help, settings
settings: help
related: troubleshooting, first-start, mcp
---
The user guide is part of BetterRecall. It works without internet and while your history is locked.

- The contents on the left list all pages. The open page shows its headings there; select one to go to it. In a narrow window the contents are behind the "Contents" button.
- In the contents, the arrow keys move and open or close a branch, Home and End go to the first and last row, and Enter opens the page. Typing letters starts a search.
- Type in the search box to look through all pages. The names of settings work too, also in your language. Pages with all your words come first. Below them, "What you might want" has up to five pages that fit what you mean, and pages with only some of your words are last. "What you might want" needs the search model. While the model is not loaded, you see only the pages with your words. If no page has all your words and the model finds nothing that fits, the guide says "No results found", even if a page has one of the words. In English, the search starts at 3 letters. The 10 best pages come first; if more pages have a word you typed in full, "Show all" lists them.
- "Learn more" at the top of a page or of a group of settings opens the page about it.
- "Set up BetterRecall again" shows the guide from the first start again.

On the command line, `betterrecall wiki` lists the pages, `betterrecall wiki shortcuts` shows one as plain text, and `betterrecall wiki --search panic` searches. It works while BetterRecall isn't running. AI apps read the guide with the tool `wiki`, see [AI clients](mcp.md).

The settings have their own search box. It finds a setting by its name, its description and, while the search model is loaded, by what you mean. A result shows the present state of the setting, such as On or Off, and opens it. For lists, folders and other text of yours it shows no state. The list shows the 10 best settings. If there are more, type more of what you look for, or select "Show all" after a complete word.
