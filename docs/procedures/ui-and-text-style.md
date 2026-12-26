# Windows and text style

How the windows of BetterRecall look and how its texts are written.

## Text

- Plain English, short sentences, "you". Say what happens, then what to do.
- Only what the reader needs to decide or act. No slogans, no reassurance ("Everything else is as you left it"), no repeating of what is visible.
- Say honestly what is not protected and what can't be undone.
- Buttons name the action: "Delete", "Export logs". Not "OK" or "Yes" for something important.
- An error says what failed, what it means for the user, and what to do. Technical detail goes into the log.
- One name for one thing. Look up how the program already calls it.
- Give numbers with units, and defaults and limits where they matter.
- Words can be read in two ways. "Clears memory" was understood as "deletes my history", so the panic key says that the saved history stays (0.8.0).
- Every text goes through the translation functions ([translations.md](translations.md)).

The same rules hold for release notes and the user guide.

## Look

The window is made with GPUI and follows the Windows 11 design (WinUI 3): its sizes, spacing, controls and states. The first version of this window was a copy of the older WinUI window of BetterRecall.

- Use the controls, colours and sizes that exist in `rust/crates/br-ui`. A new control needs a reason.
- Colours come from the theme, never fixed in a page. There is a light and a dark theme, four Catppuccin flavors with accents, and high contrast.
- Text needs enough contrast in every theme (4.5:1 for normal text).
- Cards, rows and buttons on one page have the same width and the same edges. A crooked edge is a bug.
- In a guide with steps, "Skip" and "Cancel" are at the left edge of the window, "Back", "Next" and "Finish" at the right edge.
- A banner has an action, such as "Retry", and can be closed, or it goes away by itself when the cause is gone.
- Animations are short, smooth at the refresh rate of the screen, and off or reduced with reduced motion.
- A hidden or minimized window does no work.

## Keyboard and accessibility

- Everything works with the keyboard alone, and the focus is visible.
- Esc closes a dialog without changing anything. The safe answer is the default button.
- Icons without text have a name for screen readers.
- Long texts wrap, and long dialogs scroll. Nothing is cut off at 150 % scaling or in a small window.

## Look at it

Don't judge a change by the code. Look at the window with demo data:

- `python Scripts/ui_preview.py --work <folder>` builds only the window, runs it in Windows Sandbox and saves a picture of each screen. `--shot "name=--mock --page home --mock-theme light"` chooses the screens. Without `--work` it uses a folder that may not exist on your PC.
- The window program takes the same options directly: `--mock` for demo data, `--page`, `--mock-theme`, `--mock-lang`, `--mock-edition lite`, `--motion limited`. The full list is `USAGE` in `rust/crates/br-ui/src/args.rs`.

Check for each changed screen:

1. Light and dark, and one Catppuccin flavor with an accent.
2. Narrow and wide window, 100 % and 150 % scaling.
3. English and one language with long words, such as German.
4. Empty, loading, error and full lists.
5. Lite, if the page exists there.
6. Keyboard only, and reduced motion.
