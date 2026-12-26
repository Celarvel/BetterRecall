# VBS enclave plan (1.0 and later)

Written 2026-12-05. Status: open plan for 1.0 and above. Blocked until Azure Artifact Signing can be used from Vietnam.

## Why

BetterRecall's lock stops disk theft and other Windows accounts. It does not stop code running as the signed-in user.
The Optiplex test on 2026-12-05 showed what that means in practice. A process with a shell as the user edited `settings.json`, turned `capture.excludeOwnWindows` off, raised `log.level` to debug, and clicked through consent with synthetic input.

0.4.5-beta part3 adds the cheap hardening (below). It raises the cost and makes changes visible, but code running as the user can still patch files or read process memory.
A Virtualization-Based Security (VBS) enclave is the only barrier against that. It runs code and holds keys in memory that the normal user session, including admin, cannot read.
Microsoft Recall takes the same route: its keys are bound to the TPM and Windows Hello Enhanced Sign-in Security, used inside a VBS enclave, with the service running as a protected process (`docs/versions/plan/research/research.md` section 4).

## Part3 hardening (ships first, no enclave)

1. Settings that weaken privacy change only through the UI, after Windows Hello or the password. Out-of-app edits to those keys are rejected, the safe value comes back, and a banner says so.
2. The settings file is signed with a key that can only be used after Hello.
3. Consent and privacy buttons ignore injected input and need Hello.
4. Each privacy change raises a toast and is written to the audit log.

## Requirements for the enclave

| Requirement | Detail | Status |
|---|---|---|
| Windows | Windows 11 24H2, build 26100.2314 or later, with VBS on | Older builds keep the part3 hardening only |
| Enclave code | A C/C++ enclave DLL, loaded with the VBS enclave APIs (`CreateEnclave`, `LoadEnclaveImageW`, `CallEnclave`) | Not started; the rest of the app stays Rust and calls in through FFI |
| Signing | Enclave DLLs need production signing with a VBS enclave profile through Azure Artifact Signing (formerly Trusted Signing) | **Blocker:** individuals can get it only in the US and Canada (`docs/versions/plan/research/research.md` ref 34–36). Needs support for Vietnam, or an organisation route for Celarvel |
| Test signing | Dev builds run enclaves with test signing on a test PC | Possible before the blocker clears, on a scratch machine only |

## What moves into the enclave (draft)

- **Data key unwrap**: the TPM-wrapped data key is unwrapped and kept only inside the enclave. The agent asks the enclave to decrypt or encrypt records; the plain key never enters agent memory.
- **Settings signing key**: privacy-weakening settings are signed and checked inside the enclave after a Hello gesture, so a same-user process cannot forge a valid settings file.
- **Hello binding**: the enclave releases keys only after Windows Hello confirms the user (Enhanced Sign-in Security where the PC supports it).
- **Audit log**: entries chained and sealed by the enclave, so deleting or editing them is detected.

Out of scope for the enclave: capture, OCR, embedding and the UI. Those still run in the user session, as they do in Recall. Recall's UI host leaked decrypted data to a same-user process after Hello authentication, and Microsoft called that by design (`docs/versions/plan/research/research.md` section 4). The plan has to state this limit too.

## Open questions

- Is the agent run as a protected process (PPL)? That needs a Microsoft-issued signing route as well.
- What do PCs without VBS (Lite, older Windows) show? Proposal: the part3 hardening plus a clear "no enclave protection" line on the Security page.
- Does the enclave sealing key survive Windows reinstalls and TPM resets? Data recovery has to follow the existing passphrase/backup rules.
- Performance of record decrypt through enclave calls on search-heavy pages.

## Next step

Check Azure Artifact Signing availability for Vietnam (or an organisation account for Celarvel) before each minor release. Once it is available, write the 1.0 enclave design with a test-signed prototype on a scratch PC.
