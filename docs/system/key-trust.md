# Release key trust

This page describes how BetterRecall decides which signatures it trusts, and how signing keys are replaced or withdrawn.

It was planned in November 2026 and has been in use since 0.4.2. The decisions are in the [0.4.2 plan](../versions/plan/v0.4.2-plan.md) (sections 5 and 6) and in the [plan for hybrid signatures](../versions/plan/v0.4.5-pqc-plan.md).

## Why

A single key that is built into every program has two weak points. If it is stolen, the thief can sign updates and nothing can stop them. If it is lost, no update can be signed any more and every user must install by hand. BetterRecall therefore builds in a list of keys that can be replaced step by step. The idea comes from The Update Framework (TUF).

## Two kinds of keys

| Key | Number | Signs | Used |
|---|---|---|---|
| Root | 3, any 2 must sign | Only the list of keys | A few times a year at most |
| Release | 1 active, 2 during a change | `integrity.json`, `update.json` and, since 0.7.1, `emergency.json` | Every release |

One stolen or lost root key changes nothing, because two signatures are needed. Root keys are kept offline in separate places.

## The list of keys

`trust-1.json` is built into every release. Newer lists are `trust-2.json`, `trust-3.json` and so on. Each has its signatures in a file `trust-N.sig.json`.

```json
{
  "format": 1,
  "version": 3,
  "expires": "2027-11-22T00:00:00Z",
  "root": { "threshold": 2, "keys": ["<keyid>", "<keyid>", "<keyid>"] },
  "release": { "threshold": 1 },
  "keys": {
    "<keyid>": { "role": "root", "public": "<public key>" },
    "<keyid>": { "role": "release", "public": "<public key>", "status": "active", "owner": "<name>", "since": 3, "channels": ["dev", "stable"] },
    "<keyid>": { "role": "release", "public": "<public key>", "status": "revoked", "owner": "<name>", "since": 1, "revoked": 3, "reason": "compromised" }
  }
}
```

- `keyid` is the SHA-256 of the public key.
- `version` only goes up, one step at a time. A list counts when enough root keys of the version before signed it. If the root keys change, enough of the new ones must sign too.
- `expires` limits how long an attacker who blocks updates can keep a program on an old list. An expired list does not stop BetterRecall. It only stops updates until a newer list is there. Settings > About warns 30 days before.
- `channels` says whether a key may sign test versions (`dev`), final versions (`stable`) or both.
- Unknown fields are refused.

The code is in `rust/crates/br-trust/src/lib.rs`, `verify_chain`.

## Where newer lists come from

Every update check first looks for newer lists, then for releases. The lists are files of one GitHub release with the tag `trust`. The program goes up one version at a time until the next file is missing and checks each step. Checked lists are stored in `cache\updates\trust` in the data folder. At start, a program joins the lists in the data folder and in the install folder with the built-in one, so a withdrawn key stays withdrawn even if the cache is deleted.

An installation that never checks for updates never learns that a key was withdrawn. Settings > About says so when automatic updates are off.

## What the state of a key means

| Check | Accepts | Refuses |
|---|---|---|
| Start of a program | Active and retired keys. With a revoked key the program starts and shows a warning | Unknown keys and wrong signatures (exit code 86) |
| Update | Active keys with the right channel, from a list that has not expired | All others, with the reason in Settings > About |
| Setup | Active and retired keys | Revoked and unknown keys |

A revoked key does not stop a program that is installed already. A signature has no reliable time, so nobody can tell a file that was signed before a theft from one that was signed by the thief. Stopping would hit every honest installation. Refusing updates from that key stops the attack.

## Two signature methods

Since 0.4.5 every key has two parts: ECDSA P-256 and ML-DSA-65 (FIPS 204). A future quantum computer could break the first one. A list with `"format": 2` accepts a signature only if both parts are right, and the format of a chain never changes.

Versions up to 0.4.4 cannot read the new form. Releases therefore carry both:

| Files | For |
|---|---|
| `trust-N.json`, `update.sig.json` | Programs up to 0.4.4 |
| `trust-pq-N.json`, `update.pq.sig.json` | Programs from 0.4.5 |

## Changing keys

| Case | What happens |
|---|---|
| Planned change | A new list names the old and the new key as active. After about 180 days the old key is retired |
| Stolen release key | The new list revokes the old key and adds a new one. A new release is published at once |
| Lost release key | Like a planned change, without a time in which both are used |
| Lost or stolen root key | The other two root keys sign a list with a new third one |
| Two root keys lost | The chain ends. Users must install a new version by hand |
| List will expire | Two root keys sign the next version with a new date. Lists are valid for 12 months |

The steps are in `rust/crates/br-sign/README.md`. The tool is `rust/crates/br-sign/src/main.rs`, `cmd_trust`.

## Not included

- Windows code signatures (Authenticode). They are a separate subject, see [release signing](../procedures/release-signing.md).
- An online check of keys at every start. It would need a network request.
- Keys in a hardware security key or in the Windows key store. This was planned and is not built.
- A full test run of a key change and a withdrawal with an installed version in Windows Sandbox is still open. The parts have automatic tests.
