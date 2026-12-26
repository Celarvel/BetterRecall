# br-sign

Offline release signing tool for BetterRecall (R8/R9/R10, not shipped). ECDSA P-256 keys, signatures in the JSON form `{"signatures":[{"keyid":"...","sig":"<base64 P1363>"}]}`. Design: `docs\system\key-trust.md`; final decisions: `docs\versions\plan\v0.4.2-plan.md` sections 5 and 6.

0.4.5 adds hybrid signatures (`docs\versions\plan\v0.4.5-pqc-plan.md`): every key gets an ML-DSA-65 (FIPS 204) half, and a trust file with `"format": 2` lists both halves; each signature under it carries an `mldsa65` field next to `sig`, and clients need both to verify. The half sits next to its P-256 file with `.mldsa65` appended to the full name (`release-1.pem.mldsa65`, `release-1.pub.mldsa65`): private as PKCS#8 holding the 32-byte seed, encrypted with the same passphrase; public as one base64 line. Signing commands pick the scheme from the trust chain: a format-2 chain signs hybrid, a format-1 chain signs P-256 only.

## Commands

- Generate a key pair (refuses to overwrite; prints the keyid, the SHA-256 of the public key's SPKI DER). `--encrypt` writes the private key passphrase-encrypted (PKCS#8 PBES2, scrypt + AES-256-CBC) with the passphrase from `BR_SIGN_PASSPHRASE` (12 characters or more). Every command that reads a private key decrypts an encrypted one with the same variable:
  ```
  br-sign keygen --role root|release [--encrypt] [--pq] --private <private.pem> --public <public.pem>
  ```
  `--pq` also writes the ML-DSA-65 half. For an existing key, `pq-keygen` adds it (opens the P-256 key first, so the passphrase must match; refuses a public key that is not the private key's, and refuses to overwrite a half):
  ```
  br-sign pq-keygen [--encrypt] --private <private.pem> --public <public.pem>
  ```
- Trust chain (root keys only, on the offline machine):
  ```
  br-sign trust init --eval [--pq] --root <r.pem> --threshold 1 --release <rel.pem> --expires <RFC3339> --out <dir>   (evaluation chain, see Scripts\handcheck_keys.py)
  br-sign trust init [--pq] --root <r1.pem> --root <r2.pem> --root <r3.pem> --threshold 2 --release <rel.pem> --owner "Jane Doe (@jdoe)" [--channels dev|dev,stable] --expires <RFC3339> --out <dir>
  br-sign trust next --prev <trust-N.json> [--add-release <pub.pem> --owner "..." [--channels ...]] [--retire <keyid>] [--revoke <keyid> --reason compromised|lost-possibly-stolen] [--replace-root <old keyid> <new pub.pem>] [--expires <RFC3339>] --out <dir>
  br-sign trust sign --key <root-private.pem> <trust-N.json>      (once per root key; adds to trust-N.sig.json)
  br-sign trust verify <dir>                                       (whole chain from trust-1)
  ```
  `--pq` makes a format-2 chain; every listed key needs its `.mldsa65` public half. `trust next` keeps the chain's format (a chain never changes format) and needs halves for keys it adds to a format-2 chain.
- Check a private key before a long build: decrypts it (`BR_SIGN_PASSPHRASE`) and prints its keyid; with `--trust`, also that it is an active release key, and under a format-2 chain that its ML-DSA-65 half opens and is the one listed. Signs nothing:
  ```
  br-sign key-check --key <private.pem> [--trust <trust dir> [--version <v>]]
  ```
- Sign an install layout (`integrity.json` + `integrity.sig.json`). Refuses a key that is not `active` in the newest trust file in `--trust`:
  ```
  br-sign manifest <layout-dir> --key <release-private.pem> --trust <trust dir> --version <version>
  ```
- Verify a signed layout (prints the signer, key status and keyid):
  ```
  br-sign verify <layout-dir> --trust <trust dir>
  ```
- Pack a layout into a self-extracting installer. `--trust` copies `trust-1..N.json` + `.sig.json` into the layout root; required for a signed layout:
  ```
  br-sign pack --stub <br-installer.exe> --layout <layout-dir> --trust <trust dir> --version <version> --out <BetterRecall-Setup.exe>
  ```
- Sign a release update manifest (`update.json` + `update.sig.json`; same active-key rule):
  ```
  br-sign update --installer <setup.exe> --version <version> --key <release-private.pem> --trust <trust dir> [--classic-trust <trust dir>] --out <out-dir>
  ```
  With a format-2 `--trust`, `--classic-trust` (a format-1 chain) is required: the hybrid signature goes to `update.pq.sig.json` and a P-256-only one to `update.sig.json`, which 0.4.4 and older read (they refuse unknown fields, so the classical files never carry `mldsa65`).

## Release builds

- `Scripts\build_installer.py --trust <trust dir> --key <release-private.pem>` sets `BR_TRUST_ROOT=<trust dir>` (the folder holding `trust-1.json` + `trust-1.sig.json`), checks every exe embeds `trust-1.json`, then runs `manifest`, `verify`, `pack --trust` and `update`.
- 0.4.5: with a hybrid `--trust` chain, also pass `--classic-trust <classical trust dir>`; `update` then writes both `update.pq.sig.json` and `update.sig.json`. `release_keys.py sign` does this once the vault holds `trust-pq`.
- Without `--trust`/`--key` the build is an unsigned dev build: no embedded trust, every check is skipped.
- Publish every `trust-N.json` + `trust-N.sig.json` as assets of the GitHub release tagged `trust` (`https://github.com/Celarvel/BetterRecall/releases/download/trust/`). Installs walk it from their highest verified version + 1 on each update check.
- 0.4.5: the hybrid chain is published as `trust-pq-N.json` + `trust-pq-N.sig.json` on the same release (the files keep their `trust-N` names in the vault, the layout and the embedded root; `release_keys.py` writes renamed copies to `publish\`). Hybrid builds fetch `trust-pq-N` and `update.pq.sig.json`; 0.4.4 and older keep reading `trust-N` and `update.sig.json`, so both chains stay published and renewed.

## Rules

- Private keys never leave the holder's machine; never committed, never in CI. CI builds stay unsigned; a maintainer signs CI output locally.
- Root private keys stay on the offline machine and never touch the signing or build machine.
- Each trust file is valid 12 months; sign the next one at 9 months.
- Real keys are made by `Scripts\release_keys.py ceremony`, run by the maintainer (user decision 2026-11-30, replacing "only by hand"). It keeps every key passphrase-encrypted in a vault folder (default `%OneDrive%\BetterRecall\release-keys`), and `release_keys.py sign` runs the signed `build_installer.py`. Move `root-2` and `root-3` out of the vault to separate offline copies after the ceremony; `release_keys.py status` warns while they are together.

## Checklists

Run root-key steps on the offline machine. `N` is the newest published trust version.

### First ceremony (K5)
Scripted: `python Scripts\release_keys.py ceremony --owner "Name (@handle)"` does steps 1 to 5 (encrypted keys in the vault) and, from 0.4.5, the hybrid upgrade below; then do step 6 and move two root keys offline. By hand:
1. Offline machine: `br-sign keygen --role root` three times; store the three private keys in three separate places.
2. Signing machine: `br-sign keygen --role release`; note the keyid.
3. Offline: `br-sign trust init --root r1 --root r2 --root r3 --threshold 2 --release rel.pub --owner "Name (@handle)" --expires <now + 12 months> --out trust\`.
4. Offline: `br-sign trust sign --key r1.pem trust\trust-1.json`, then the same with `r2.pem`.
5. `br-sign trust verify trust\`. Copy `trust\` (public files only) to the build machine.
6. Upload `trust-1.json` + `trust-1.sig.json` to the `trust` release.

### Hybrid upgrade (0.4.5, once)
Scripted: `python Scripts\release_keys.py ceremony --pq` with all three root private keys back in the vault. By hand:
1. `br-sign pq-keygen --encrypt` for each root key and the release key.
2. `br-sign trust init --pq ... --out trust-pq\` with the same roots, threshold and release key; sign with two roots; verify.
3. Upload `trust-pq\trust-1.json` + `trust-1.sig.json` as `trust-pq-1.json` + `trust-pq-1.sig.json` to the `trust` release. Keep `trust-1..N` there.
4. Move root-2 and root-3 (both halves) offline again.

### Planned release-key rotation (yearly, or moving to a hardware key)
1. Signing machine: `br-sign keygen --role release` gives key B.
2. Offline: `br-sign trust next --prev trust-N.json --add-release B.pub --owner "..." --out trust\` (A and B both `active`).
3. Sign with two root keys; `br-sign trust verify trust\`.
4. Upload `trust-(N+1)` to the `trust` release; sign the next release with B.
5. 180 days later: `trust next --retire <A keyid>`, sign with two roots, upload.

### Compromised release key
1. New key B as in rotation step 1.
2. Offline: `trust next --prev trust-N.json --add-release B.pub --owner "..." --revoke <A keyid> --reason compromised` (or `lost-possibly-stolen`).
3. Sign with two roots, verify, upload, and publish a release signed with B at once.

### Lost release key (no theft possible)
1. `trust next --retire <keyid>` plus `--add-release` for the new key; sign with two roots; upload.

### Add a maintainer
1. They run `br-sign keygen --role release` on their own machine and send only the public key and keyid.
2. Confirm the keyid through a second channel (a call, or in person).
3. Offline: `trust next --add-release their.pub --owner "Name (@handle)" [--channels dev]`; sign with two roots; upload before their first signed build.

### Maintainer leaves
1. `trust next --retire <their keyid>` (or `--revoke ... --reason lost-possibly-stolen` if the key may be in someone else's hands); sign with two roots; upload.

### Lost or stolen root key
1. The two remaining root keys: `trust next --replace-root <old keyid> new-root.pub` (threshold stays 2); sign with both; upload.
2. Two root keys lost: the chain cannot continue. Publish a build with a new `trust-1.json` and tell users to reinstall by hand.

### Trust renewal (every 9 months)
1. `trust next --prev trust-N.json --expires <now + 12 months>`; sign with two roots; verify; upload.
2. From 0.4.5: do the same for the hybrid chain (`trust-pq\`, published as `trust-pq-N`). Every other checklist here also applies to both chains.
