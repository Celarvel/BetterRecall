# Writing a page of the user guide

How a page of the user guide is written, turned into command line text and shortened for AI apps.

**Where the pages are.** On `main` the Markdown pages are in [docs/userguide](../userguide/), for reading on GitHub. On the branch `v080` (0.8.0, not released) they are in `docs/wiki`, and only there are they part of the program: `Scripts/wiki.py`, `Scripts/meaning.py`, the crate `br-wiki`, the AI texts in `docs/wiki/ai` and the command `betterrecall wiki` do not exist on `main`. Until `v080` has moved its pages to `docs/userguide` too, edit a page on `v080` in `docs/wiki` and copy the Markdown to `docs/userguide` on `main`. The paths and commands below are those of `v080`.

The same page is shown in three places:

- in the window (Settings > User guide), as Markdown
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
asks: which keys can I press | the shortcut is already used by another program | #the-panic-key what does the panic key do
pages: shortcuts
settings: shortcuts
keys: hotkeys.search, hotkeys.timeline
related: search, privacy
---
```

| Line | Needed | What it is |
|---|---|---|
| `title` | yes | Name of the page. |
| `group` | yes | Branch of the contents. Use an existing one unless there are three pages for a new one. A new group also needs its name in all languages (`Scripts/i18n_catalog.py extract`, then `delta` and `merge`). |
| `order` | yes | Place in the contents. The pages of a group stand together. |
| `summary` | yes | One sentence, shown below the title and in the contents. |
| `asks` | yes | 3 to 10 example questions for the search, see below. |
| `pages` | if there is one | Pages of the app that this page explains ("Learn more" there opens it). |
| `settings` | if there is one | Settings pages that this page explains. |
| `keys` | if there is one | Settings that this page explains. Each key is in one page only. |
| `related` | if there is one | Pages for "See also". Every page that the text links to must be here. |
| `source` | no | Text comes from this file instead, such as `../recall-gate/code.md`. |
| `draft` | no | `true` keeps the page out of the app. |

`asks` helps the search by meaning find the page. The app, the command line, the AI text and the search results never show these questions. They can be read in the source file.

- Write what people type when something annoys them: "it fills up my drive", not "How do I configure storage limits?". English is enough: the search model compares other languages with it.
- Ask only what the page answers.
- Put ` | ` between two questions. `#section-name` in front of a question opens that section.
- Don't use sayings or words with a second meaning: "does it phone home" also matched a question about the inventor of the telephone.
- After a change, rebuild the vectors: `python Scripts/meaning.py build --model <folder>`.

Every page has its own icon in `page_glyph` (`rust/crates/br-ui/src/views/help.rs`), and no icon stands twice in a group. A page about a page or section of the app has the icon the app shows there. For others choose a glyph that is in both Segoe Fluent Icons and Segoe MDL2 Assets, the icon font of Windows 10.

Settings that the guide leaves out on purpose are in `NOT_IN_GUIDE` in `Scripts/wiki.py`, such as Developer Mode.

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

A page can show live controls of the app, such as the log level. They work only in the window, so the page always has steps for everybody else:

```
<!-- controls: log-level, logs -->
1. In BetterRecall, open Settings > User guide > Diagnostics & feedback.
2. Select "Export logs" and choose where to save the file.
```

The window shows the controls instead of the list directly below the line. GitHub, a website and the command line show only the list. It must make sense alone: where to go in the app, full addresses, links. What everybody must know stands outside the list. The AI text says that the user does these steps, not the AI app.

The names are fixed: `log-level`, `logs` (export logs, copy diagnostics), `report-problem`, `github-issues`, `email`. They are in `CONTROLS` in `rust/crates/br-wiki/src/markdown.rs` and are drawn by `render_control` in `rust/crates/br-ui/src/views/help.rs`. `check` refuses other names and a line without numbered steps below it.

The words that lead a search straight to "Diagnostics & feedback" (crash, bug, logs and so on, in all languages) are in `rust/crates/br-wiki/src/feedback_words.txt`.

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
| `[br-feedback@celarvel.com](mailto:br-feedback@celarvel.com)` | The address alone. It is the only email address allowed, without a subject or other parts. |
| `<!-- controls: logs -->` | Nothing. The steps below it are shown. |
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

`docs/wiki/ai/<page>.md`, for the MCP tool `wiki`. Open the Markdown page from step 1, not the text from step 2, and write a short version by hand. An AI client pays for every word, so only facts stay.

```
---
about: age and size limits, full drive
full: 0123456789ab
---
```

| Line | What it is |
|---|---|
| `about` | A few words for the list of pages, 60 characters at most. |
| `full` | Hash of the full page (title, summary, keys and text) when this text was written. `stamp` fills it in; write `-` in a new file. |
| `source` | Only when the text comes from another file, such as `../../recall-gate/code.mcp.md`. |

Rules:

- Very short: fragments, each fact once, no filler. No invented abbreviations. Never drop "not", "only", "never", a number or a unit.
- Keep: what it does, setting keys, defaults, limits, values, menu paths, commands, what can go wrong, what can't be undone.
- Leave out: greetings, reasons, repeated things, how something looks.
- Name every key of the page's `keys` line. A setting is one line: key in code marks, name in "quotes", default, values, limits. The default stands behind the key as "default X", because a search for the key gives only this line: `on`, `off`, a number, `empty`, or the value in code marks.
- Nothing that isn't in the page or in the code. Defaults and limits: `tests/fixtures/contracts/Settings.json` and `settings_schema.rs`. If the page is wrong, correct the page first.
- Use the headings of the full page, spelled the same. Leave out a heading when nothing below it remains.
- No links and no list of pages at the end. Name another page by its id ("page recovery"). The tool adds sections, previous, next and related pages.

Example. From the full page:

```
## By size

- **Maximum size (GB)**: the database and the pictures. The default is 20 GB. Saved replays don't count.
- **Overwrite oldest**: what happens at a limit. When off, capture pauses. When on, the oldest captures are deleted to make room. They can't be brought back.
```

to the AI text:

```
## By size
- `storage.maxGb` "Maximum size (GB)": default 20, 1 to 20000. Database plus pictures, no saved replays.
- `storage.overwrite` "Overwrite oldest": default off = capture pauses at a limit. On: oldest captures deleted, can't be undone.
```

What the tool answers:

| Call | Answer |
|---|---|
| no arguments | The list of pages with `about`, nothing else |
| `page` | The AI text and the way on. Above 6000 characters only the first part and the names of the sections |
| `page` and `section` | That section with the parts below it |
| `query` | Up to 8 places with page and section. A setting key gives its line. Without a place that has all words: the closest ones |
| wrong page or section | An error that names near pages, or the sections there are. A part of a name that fits several sections names those |

When the text is written, record that it belongs to the present full page:

```
python -I -X utf8 Scripts/wiki.py stamp storage
```

`check` fails from then on when `storage.md` changes. Read what changed, correct the AI text, and stamp again. Never stamp a page without reading it: the hash is the only sign that the two texts agree.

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

`write` renews the contents list `docs/wiki/README.md`. `check` fails when a setting or page of the app has no guide page, a name is not the one in the app, a link leads nowhere, Markdown is used that is not allowed, a page does not become clean ASCII, or an AI text is missing or older than its page. It also finds what a reader loses without a message: table rows with more or fewer cells than the head, a heading with nothing below it, two headings with the same name, a code block without its end, code behind 4 spaces, a default that is not the one in the program, a page without its own icon, and a group without a translation. It needs cargo.

## Checklist for a page

1. Facts checked in the code, names as in the app.
2. Header complete, every linked page in `related`, every key in one page only.
3. `wiki.py text <page>` read from top to bottom, Markdown corrected.
4. AI text written again from the Markdown, then `wiki.py stamp <page>`.
5. `wiki.py write` and `wiki.py check` without problems.
6. Page looked at in the window: `--page help:<page>`.
