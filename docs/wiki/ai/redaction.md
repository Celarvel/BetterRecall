---
about: what is blacked out, limits, no text recognition
full: 5569fca7e618
---
Private text blacked out in picture and stored text, on this PC, before saving. Also window titles and speech. Settings > Privacy & Security > Redaction.

## What can be hidden
Default on:
- `privacy.redactPasswords` "Hide passwords": password boxes in active window, text after words such as "Password:".
- `privacy.redactCards` "Hide card numbers": valid check digit.
- `privacy.redactIds` "Hide IBANs and ID numbers": IBANs, US social security numbers, numbers after "ID", "passport".
- `privacy.redactBirthDates` "Hide birth dates": after words such as "Date of birth".

Default off:
- `privacy.redactEmails` "Hide email addresses": then not searchable.
- `privacy.redactPhones` "Hide phone numbers"
- `privacy.redactNames` "Hide people's names", `privacy.redactAddresses` "Hide street addresses": local model, misses names, can hide ordinary words. Not in Lite. Model missing: stay readable, banner says so; "Open Models" downloads, "Ignore" only hides banner.

## It is not perfect
- Very small letters misread, can stay readable. Larger `capture.maxWidth` helps, slower.
- Replay: new text readable until screen read.
- Visible password can be saved if password box search fails in that window.

Pause before sensitive work.

## Without text recognition
`privacy.requireTextRecognition` "Save only with text recognition": default on. Text recognition not installed and something to hide: no new screens saved, replays black. Off: saved with private text readable, banner stays.

Text recognition switched off (`ocr.enabled`): only titles, speech, password boxes covered.

## Older captures
New kind does not change saved pictures. Captures saved without text recognition: Settings > Capture & Search > Search and index > "Update older captures" reads and blacks out. Can't be undone.
