# Translations

How the texts of the program are translated. BetterRecall has 10 languages: English and 9 translations.

| Code | Language | Code | Language |
|---|---|---|---|
| `ja` | Japanese | `fr` | French |
| `ko` | Korean | `pt-BR` | Portuguese (Brazil) |
| `de` | German | `vi` | Vietnamese |
| `zh-CN` | Chinese (Simplified) | `ru` | Russian |
| `es` | Spanish | | |

The English text itself is the key. There are no separate names for texts.

From 0.8.0 on, each `locales` folder also has an `en.json`. It holds the English text that is shown where it differs from its key. To reword an English text, change it there; the key and the code stay as they are. Then check whether the translations still fit.

## Where the texts are

| Part | Files | In the code |
|---|---|---|
| Window | `rust/crates/br-ui/locales/<code>.json` | `tr`, `trf` and `trn` in `rust/crates/br-ui/src/i18n.rs` |
| Setup | `rust/crates/br-installer/locales/<code>.json` | `rust/crates/br-installer/src/strings.rs` and `assets/tour/tour.json` |
| Notifications (0.8.0) | `rust/crates/br-agent/locales/<code>.json` | `Lang::say` in `rust/crates/br-agent/src/host/lang.rs` |

The command line and the MCP server are English only.

`tr("Text")` is a fixed text, `trf("{0} of {1}", ...)` has values in it, `trn` chooses between one and many.

## Steps for a new or changed text

Run all commands from the root of the repository.

1. Write the English text in the code ([ui-and-text-style.md](ui-and-text-style.md)). Use a whole sentence with `{0}` for a value. Don't build a sentence from parts, because other languages have another order.
2. Update the list of keys. This writes `rust/crates/br-ui/locales/keys.json`:

   ```
   python -I -X utf8 Scripts/i18n_catalog.py extract
   ```

3. Get the texts that are missing somewhere, with the place where they are used:

   ```
   python -I -X utf8 Scripts/i18n_catalog.py delta artifacts/missing.json
   ```

4. Make one file per language in a folder, such as `artifacts/new/de.json`: a JSON object with the English text as key and the translation as value.
5. Merge them, and remove texts that no longer exist:

   ```
   python -I -X utf8 Scripts/i18n_catalog.py merge artifacts/new
   python -I -X utf8 Scripts/i18n_catalog.py prune
   ```

6. Check:

   ```
   python -I -X utf8 Scripts/i18n_catalog.py check
   ```

For Setup the commands are `setup-delta`, `setup-merge`, `setup-prune` and `setup-check`; there is no extract step. On the branch `v080`, the notifications have `agent-merge`, `agent-prune` and `agent-check`, and their `keys.json` is kept by hand.

`check` and `setup-check` must report 0 missing, 0 extra and 0 problems. The release build runs both.

## Rules for a translation

- Keep every `{0}`, `{1}` and every line break.
- Keep product and feature names as the other texts of that language do. Look up how a word was translated before, and use the same word.
- Short: a button that is much longer than the English one can break the layout. Look at the window: `--mock-lang <code>` starts the demo mode in a language.
- Translate the meaning, not the words. "Off" for a switch and "off" in a sentence can be two words.
- Never drop a "not", an "only" or a limit.
- Changing even one letter of an English text makes a new key. All 9 translations have to be done again for it, so correct the English text before you translate.
- The files are UTF-8. Don't edit them with a tool that writes another encoding, and use `-X utf8` with Python.
- Say in the pull request who checked the translation: a speaker of the language, or only a machine.

A person who finds a wrong word can change it directly in the `<code>.json` file and run `check`.
