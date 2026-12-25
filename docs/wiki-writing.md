# Writing a page of the user guide

The user guide is `docs/wiki/*.md`. The same page is shown in three places:

- in the window (Settings > Diagnostic & Feedback > Help), as Markdown
- on the command line (`betterrecall wiki <page>`), as plain ASCII, made from the Markdown by fixed rules
- by the MCP server, as a short text for AI clients, written by hand in `docs/wiki/ai/<page>.md`

The order is always the same: Markdown first, then the command line, then the AI text. The AI text is written from the original Markdown, never from the ASCII. When a page changes, do steps 2 and 3 again.

## Step 1: the Markdown page

One file per page. The file name is the name of the page on the command line, so keep it short: lower case letters and `-` only.

Every file starts with its header:

```
---
title: Keyboard shortcuts
group: Every day
order: 160
summary: The keys that work in every app, and how to change them.
pages: shortcuts
settings: shortcuts
keys: hotkeys.search, hotkeys.timeline
related: search, privacy
---
```

| Line | Needed | What it is |
|---|---|---|
| `title` | yes | Name of the page. |
| `group` | yes | Branch of the contents. Use an existing one unless there are three pages for a new one. |
| `order` | yes | Place in the contents. The pages of a group stand together. |
| `summary` | yes | One sentence, shown below the title and in the contents. |
| `pages` | if there is one | Pages of the app that this page explains ("Learn more" there opens it). |
| `settings` | if there is one | Settings pages that this page explains. |
| `keys` | if there is one | Settings that this page explains. Each key is in one page only. |
| `related` | if there is one | Pages for "See also". Every page that the text links to must be here. |
| `source` | no | Text comes from this file instead, such as `../recall-gate/code.md`. |
| `draft` | no | `true` keeps the page out of the app. |

Parts of a page:

1. One short paragraph that says what the thing does. No heading above it.
2. Sections with `##`. Each answers one question: what it does, how to use it, limits. A section with several parts may use `###`. No other levels, and no `#`: the title comes from the header.
3. No "See also" section. It is made from `related`.

Style:

- Plain English, short sentences, "you". Say what happens, then what to do.
- Name settings, buttons and pages exactly as in the app: settings in **bold**, buttons and page names in "quotes".
- Give defaults, limits and what can't be undone. Leave out filler, praise and promises.
- Describe only what the program does now. Check it in the code.
- Two or more things with the same facts: a table. Steps in order: a numbered list. Otherwise a list with `-` or a sentence.
- Table cells: short. A cell longer than about 15 words belongs into the text, because the command line shows it as a narrow column.
- Say in words what a picture would show. Pictures are not allowed.

Allowed Markdown is only what the table in step 2 lists. `Scripts/wiki.py check` reports everything else.

## Step 2: the command line text

Nobody writes this text. `rust/crates/br-wiki/src/ascii.rs` makes it with one fixed form for each Markdown element, so the same page always gives the same text.

| Markdown | Command line |
|---|---|
| Title from the header | `===== Title =====`, then the summary |
| `## Heading` | `--- Heading ---` |
| `### Heading` | `-- Heading --` |
| Paragraph | Text, wrapped to the console width, 80 when piped |
| `**bold**`, `*slanted*`, `` `code` `` | The words without the marks |
| `- item` | `- item`; a list inside a list is 2 spaces further right |
| `1. item` | `1. item`, counted up from the first number |
| `[text](page.md)` | `text [page]` |
| `[text](page.md#some-heading)` | `text [page some-heading]` |
| `[text](https://example.com)` | `text (https://example.com)` |
| Table | Columns with 2 spaces between them and a line of `-` below the head. A column that is too wide is wrapped; then the rows have an empty line between them. |
| Code block | 4 spaces before each line, never wrapped |
| `> **Note:** text` | `! Note: text` |
| Character outside ASCII | Its plain form: `...` for an ellipsis, `->` for an arrow, the letter without its accent |
| `related`, previous and next page | `--- See also ---` with the command that opens each page |

What stands in `[ ]` after a link is what you type after `betterrecall wiki`.

Example. This Markdown:

```
## The panic key

**Panic** locks at once. See [Security](security.md).

| Press | What it does |
|---|---|
| First | Locks |
| Second | Deletes the last minutes |
```

becomes:

```
--- The panic key ---

Panic locks at once. See Security [security].

Press   What it does
------  ------------------------
First   Locks
Second  Deletes the last minutes
```

Read the whole page as text:

```
python -I -X utf8 Scripts/wiki.py text shortcuts
```

If it reads badly, change the Markdown, not the rules. Usual reasons:

- A table with long cells: turn it into a list or move the long part into the text.
- A sentence that needs bold or code marks to be understood: put the name in "quotes" or change the sentence.
- A link text such as "here": use the name of the page.

A new rule needs a new row in the table above and in the test `each_element_has_one_form_u7`.

## Step 3: the AI text

`docs/wiki/ai/<page>.md`, for the MCP tool `wiki`. Open the Markdown page from step 1, not the text from step 2, and write a short version by hand:

- Caveman ultra: facts only, no articles and filler, no full sentences needed.
- Keep: what it does, setting keys, defaults, limits, values, menu path, what can't be undone.
- Leave out: greetings, reasons, repeated things, how something looks.
- Markdown is allowed. Keep the headings of the full page where a part remains, so sections have the same names.
- No list of pages at the end. The tool adds sections, previous, next and related pages.
- The header names the full page's state (a hash), so the check finds an AI text that is older than its page.

## Translations

There are none yet. The place for them is `docs/wiki/<language>/<page>.md`, with the language names of the app, such as `docs/wiki/de/shortcuts.md`. Only the window will show them. The command line and the MCP server stay English.

- The file name is the English one. Translate the headings, but keep their number, order and level. The page name and the heading names in links always come from the English page, so write links as there: `[Tastenkürzel](shortcuts.md#the-panic-key)`.
- The header needs only `title` and `summary`. The rest comes from the English page.
- A missing translation, or one with other headings than the English page, shows the English page.

## Check

```
python -I -X utf8 Scripts/wiki.py write
python -I -X utf8 Scripts/wiki.py check
cargo test -p br-wiki
```

`write` renews the contents list `docs/wiki/README.md`. `check` fails when a setting or page of the app has no guide page, a name is not the one in the app, a link leads nowhere, Markdown is used that is not allowed, or a page does not become clean ASCII. It needs cargo.

## Checklist for a page

1. Facts checked in the code, names as in the app.
2. Header complete, every linked page in `related`, every key in one page only.
3. `wiki.py text <page>` read from top to bottom, Markdown corrected.
4. AI text written again from the Markdown.
5. `wiki.py write` and `wiki.py check` without problems.
6. Page looked at in the window: `--page help:<page>`.
