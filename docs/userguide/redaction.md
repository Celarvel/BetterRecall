---
title: Private text
group: Privacy and security
order: 220
summary: What is blacked out before a screen is saved, and where this can fail.
asks: black out my email address and phone number | #it-is-not-perfect it did not hide my name | it blacks out the wrong words | #older-captures hide private text in old screenshots too
settings: redaction
keys: privacy.requireTextRecognition, privacy.redactPasswords, privacy.redactCards, privacy.redactIds, privacy.redactBirthDates, privacy.redactEmails, privacy.redactPhones, privacy.redactNames, privacy.redactAddresses
related: privacy, capture, text-recognition, replays, delete
---
BetterRecall reads the screen on this PC and blacks out private text in the picture and in the stored text. This also covers window titles and what is said.

## What can be hidden

On from the start:

- **Hide passwords**: password boxes in the active window, and text after words such as "Password:".
- **Hide card numbers**: payment card numbers with a correct check digit. For Arabic and Persian digits the length is enough.
- **Hide IBANs and ID numbers**: IBANs, US social security numbers, and numbers after words such as "ID" or "passport".
- **Hide birth dates**: dates after words such as "Date of birth".

Off from the start:

- **Hide email addresses**: search then no longer finds them.
- **Hide phone numbers**
- **Hide people's names** and **Hide street addresses**: found by a model on this PC. It can miss names and hide ordinary words. Not part of Lite. If the model is missing or does not load, names and addresses stay readable, and a banner says so. "Open Models" leads to the download. "Ignore" hides the banner but changes nothing else: names and addresses stay readable.

## It is not perfect

BetterRecall hides what it recognizes. It can miss private text and can hide harmless text. Known cases:

- Very small letters can be misread, so private text in them can stay readable. A larger **Largest picture width (px)** in the [capture settings](capture.md) helps, but reading then takes longer.
- In a replay, text that has just appeared is readable until BetterRecall has read the screen.
- A password that you made visible can be saved if the search for password boxes fails in that window.

Pause BetterRecall before you do something sensitive.

## Without text recognition

BetterRecall needs text recognition to find private text. **Save only with text recognition** is on by default: while text recognition is not installed and something should be hidden, new screens are not saved and replays stay black. If you turn it off, screens are saved with private text readable, and a banner stays until text recognition is there.

If you turn off text recognition itself, only window titles, speech and password boxes are still covered.

## Older captures

Turning on a new kind does not change pictures that are already saved. Captures that were saved without text recognition can be read and blacked out later with "Update older captures" in Settings > Capture & Search > Text recognition and search. This can't be undone.
