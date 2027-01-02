# Bug sweep 26

Bug sweep 26 ran on 2027-01-02 against 0.8.0 (`v080` at `a12a6a43`). It was a full code sweep: two Gemini 4 Neon agents and four Claude agents read a frozen copy with the code graph, each one a part of the code, and two more Claude agents read the commits since sweep 25. Every finding was checked again in the code. None was seen in the running app.

## Result

66 findings: 1 high, 25 medium, 40 low. All are fixed in 0.8.0. One more was dropped, because the tests it called broken pass.

Somebody who did not write the fixes reviewed them and found 6 faults in them (4 medium, 2 low), which are fixed too:

- A screenshot that was asked for before an automatic pause, but not taken yet, could still be taken in the pause (A3).
- With chat or search history off, saving any setting after a restore would have deleted the chats or searches of the earlier history (C1).
- After an upgrade, a monitor that was unplugged at the first start could count as checked (H8).
- Two clicks on the monitor boxes before saving could leave an unchecked monitor in use (H8).
- Stops by a game or by battery power counted as failed device checks (G4).
- The question before a change of the recovery code talked about lower privacy protection (B2).

Not proven on a real PC: D6 needs Windows in another language. Open: H3, whether live pictures for AI apps and Recall Gate rules should get the check for explicit text too. They get the image filter.

## Findings

| ID | Level | Fault | Cause | Fix | Commit |
|---|---|---|---|---|---|
| A1 | High | A saved searchable replay kept the title and website of a window covered for explicit text. | A sample that reused the masks of the last read did not know which windows were covered. | The covered windows are kept with the masks. | ? |
| H2 | Medium | A title that changed during the capture was saved for a covered window. | The title was looked up by its text. | The window handle decides. | ? |
| H6 | Low | Overlapping covered areas were painted twice. | The areas were not cut against each other. | Parts that are already covered are left out. | ? |
| A2 | Medium | An excluded title was noticed up to 0.5 s after a tab switch. | Only window changes triggered the check. | A title change triggers it too, only when title patterns are set. | ? |
| A3 | Medium | A picture taken during an automatic pause could be saved. | The pause did not reach pictures already on their way. | The pipeline knows the pause and drops them. | ? |
| A4 | Low | A program name in other upper or lower case was not recognized. | Exact comparison. | Case is ignored. | ? |
| H5 | Low | One failed load turned the explicit text check off until a restart. | The failure was remembered as "no model". | The error is returned and the model is tried again. | ? |
| B2 | Medium | The recovery code could be changed without a fresh identity check. | The check was only in the window. | The background program asks for it itself. | ? |
| B3 | Medium | "Export logs" held the addresses of Local AI and Home Assistant. | The keys were not on the hidden list. | Every address is hidden. | ? |
| B4 | Medium | The review of an imported rule left out a part of its steps. | The list of powerful steps showed the program only. | It shows the arguments too. | ? |
| B5 | Medium | A spelling mistake inside a rule step was ignored. | Unknown keys were only checked at the top level. | Error when saving. Saved rules still load, the key is noted in the log. | ? |
| B6 | Low | An empty `days`, or `days` without a time, was accepted. | No check. | Error when saving. | ? |
| C1 | Medium | Replays, chats and searches deleted after a restore came back with "Go back". | The deletes did not reach the history kept aside. | They are written down and applied there too. | ? |
| C2 (= G6) | Medium | Passwords and IDs in other digits stayed in the window title. | Only the digits 0 to 9 were recognized. | All decimal digits count. | ? |
| G7 | Medium | IDs, phone and account numbers in other digits stayed readable when only the name model found them. | The check of the number used the digits 0 to 9. | Digits are converted before the check. | ? |
| C3 | Low | A test of the release build expected 10 models, there are 11. | The list was not updated with the text model. | List updated. | ? |
| C4 (= B7) | Low | A self-test of the program and a test helper used a fixed folder of a developer PC. | Default path. | They use a folder that exists on every PC. | ? |
| A5 | Low | The docs said speech in the buffer is dropped at a pause or a lock. It is still written down and saved. | The page described another behavior. | Page corrected. | ? |
| D5 | Low | A page about text recognition described the old precision order. | Not updated. | Updated. | ? |
| D1 | Medium | Another device for the image filter was saved without a check of its results. | The reference was only made for the first device. | Every device is compared with fp32. | ? |
| D2 | Medium | The speech model could load twice during a move. | A request did not see that the model was taken out. | It answers "loading" meanwhile. | ? |
| D3 | Low | A laptop that first loaded the filter on battery never tried its built-in graphics again on mains power. | The saved choice did not contain the power state. | It does now. Such laptops check the filter once more after the update. | ? |
| D4 | Low | A long report held up the keepalive of the worker. | One lock for building and writing. | Two locks, the order stays. | ? |
| D6 | Medium | OS Integrity skipped tasks of the SYSTEM account on Windows in some languages. | The name was compared in English. | The name comes from Windows. | ? |
| D7 | Low | A guide question with a page name found nothing when the best match was on another page. | The page was filtered after the search. | Matches of the page come back. | ? |
| D8 | Low | In Setup, slow scrolling with a touchpad moved nothing. | Each small step was rounded down to nothing. | The rests are added up. | ? |
| D9 | Low | Pictures in Setup had no description for screen readers. | The text was not passed on. | Every picture has one, in all languages. | ? |
| G1 (= B1) | Medium | A model set by hand to the built-in graphics was moved away. | The rule for saving power came before the choice. | The choice wins. | ? |
| G2 | Medium | Models that loaded during a game still went to the graphics card first. | Only loaded models were moved. | Their wanted place is changed too. | ? |
| G3 | Low | A model did not return after a short game. | The return was tried once, while the move away still ran. | It is tried again. A device chosen during the game is kept. | ? |
| G4 | Low | After sleep, a move or a check counted as too slow and was blocked or repeated. | The time asleep was counted, and failed checks had no limit. | Sleep is left out, and a check gets three tries. | ? |
| G5 | Low | The Hardware list named the battery although the laptop mode was the reason. | One text for both. | Own text. | ? |
| G8 | Low | In five languages the tray text of the panic key was cut off before its end. | Windows shows 127 characters. | The tray shows the next step only. | ? |
| E1 | Medium | Editing a message or event step deleted its other values. | The editor replaced the table with the text. | It changes the value inside the table. | ? |
| E2 | Medium | A rule added or deleted in the code view was lost at the next key press. | The code editor kept its old text. | It is told about the change. | ? |
| E3 | Medium | The no-network card left out the AMD packages. | It read another setting than the download. | Same function for both. | ? |
| E4 | Medium | The protections text promised a check that was switched off. | One text for both settings. | Own text. | ? |
| E5 | Medium | A time limit written in the trigger won over the one set in the editor. | The editor wrote to the other place. | It reads and changes the one that counts. | ? |
| E6 | Low | In Lite, a hidden replay shortcut blocked its keys. | The hidden row could not be changed. | The keys can be used, the replay shortcut is then empty. | ? |
| E7 | Low | "Reset to default" for AMD left a change unsaved. | The row below was not reset. | Both are. | ? |
| E8 | Low | The test stand-in for the background program behaved differently. | It had grown apart. | It follows the real one for identity checks, settings, deletes and locks. The check of whole rule files is left out. | ? |
| E9 | Low | In Lite, the MCP page showed full pictures as on and named replays, which Lite does not have. | It read the stored setting. | It shows what the edition has. | ? |
| E10 | Low | The question before a change to Lite text recognition came at the wrong time on laptops. | Only one power state was looked at. | Both are. | ? |
| E11 | Low | "Skip" in the first-start guide dropped a choice without a question. | Only Escape asked. | Both ask. | ? |
| E12 | Low | In Lite, a rule for audio captures did not say that it needs the full edition. | Only transcript rules were checked. | Audio captures are checked too, and the rule shows its kind. | ? |
| F1 | Medium | Deleting the last minutes missed captures of the current second. | Times were sent without milliseconds. | They are sent with them, and recent deletes name a span. | ? |
| F2 | Low | The next page of the Timeline left out captures of the same second. | Same cause as F1. | Same fix. | ? |
| F3 | Low | A copied key stayed on the clipboard after locking. | It was only cleared by a timer. | Locking clears it. | ? |
| F4 | Medium | "Delete everything" from outside left replays visible on the open page. | The page only knew single deletes. | It empties at once and stops an export. | ? |
| F5 | Medium | Keys in Ask mode acted on hidden search results. | The key handler did not look at the mode. | It does. | ? |
| F6 | Low | The button of a long question worked before its short delay was over. | The delay was only in short questions. | Both have it. | ? |
| F7 | Low | A message of a finished replay export could show after locking. | No check of the lock. | Checked. | ? |
| F8 | Low | Home kept old pictures after screens were read again and redacted. | Home was not told. | It loads them again. | ? |
| F9 | Low | Typed text stayed in the reset fields after "Back". | Not cleared. | Cleared. | ? |
| F10 | Low | Long AI text in the viewer ran out of its column. | No width limit. | It wraps. | ? |
| F11 | Medium | The question before a picture is sent to AI had an old fixed text in Search. | Own copy. | One text for all places. | ? |
| F12 | Low | Enter and Escape did nothing in the recovery code field. | No handler. | Added. | ? |
| F13 | Low | Pauses stayed in memory on the Timeline after locking. | Not cleared. | Cleared. | ? |
| F14 | Low | A late error of an older chat showed in the open one. | No check of the chat. | Checked. | ? |
| F15 | Low | "What's new" opened on the main monitor. | Fixed place. | It opens where the mouse is. | ? |
| F16 | Low | A warning went to the console only. | Wrong call. | It is in the log. | ? |
| F17 | Low | Some files had no licence header, and "Unlock" on the Replays page did nothing. | Left out. | Added. | ? |
| H4 | Low | "Select text" on a screen without text waited 21 seconds or said the text can be selected. | An empty reading was not saved. | It is, and the message says so. | ? |
| H7 | Low | A notification that arrived while another was shown could be lost. | The queue was written back over it. | It is added. | ? |
| H8 | Medium | The monitor boxes could name the wrong monitor and turn an unchecked one on again. | They went by number. | Unchecked monitors are kept by identity. | ? |
| H9 | Low | Deleting by app did not find the name shown in the window. | It compared with the program name only. | Both work. | ? |

Two IDs with a second one in brackets were found twice. A1 was also found as H1.

## Tests

More than 50 new tests guard the fixes. Without one: A2 (needs real window events), C4, E8 in part, F6, F8, F10, F11, F15 to F17 (layout, texts and headers).
