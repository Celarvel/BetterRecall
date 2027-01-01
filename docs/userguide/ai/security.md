---
about: unlock, relock, key protection, limits
full: 30120af0f75e
---
Encrypted on this PC. Unlock: Windows Hello or password. Settings > Privacy & Security > Security.

## What this does and does not protect
Protects against: stolen drive, other accounts on this PC. Not against: malware under your signed-in account, programs with administrator rights.

## Unlock
- `security.requireUnlock` "Require unlock to view history": default on. Off: anyone at the unlocked PC can search.
- `security.unlockMethod` "Unlock method": `hello` (default), `password` (6 to 256 characters, less safe, waiting time after wrong tries).

No Windows Hello: set a password, else anyone using the Windows account can set one.

## When it locks again
- `security.foregroundRelockMin` "Relock while open after": minutes without input, default 30, 15, 60.
- `security.backgroundRelockMin` "Relock after closing or minimizing": default 0 = at once, 5, 10, 15, 30, 60.
- `security.lockOnSessionLock` "Lock the history when Windows is locked": default on.
- `security.unlockTimeoutMin` "Lock scripts and AI apps after (minutes)": default 15, 1 to 1440. Decides how long programs read only when `ipc.workWhileLocked` is off; when on, its end stops running requests and ends "Allow for 15 minutes".

`ipc.workWhileLocked` default on: allowed programs go on reading after automatic lock. Lock button and panic key always stop them.

## The encryption key
`security.keyProtection` "Key protection", default `auto`:
- `auto`: TPM if present.
- `tpm`: always TPM.
- `passphrase`: asked at each start, 8 to 1024 characters, not the unlock password.
- `dpapi`: Windows. Anyone signed in to the account could open the history.

No TPM: no security guarantee, passphrase strongest. TPM or Windows key works only on this PC; lost when TPM cleared or Windows reinstalled. Create recovery code first (page recovery).

## Windows and memory
- `security.excludeOwnWindows` "Hide BetterRecall windows from capture": default on. Empty in screenshots and screen sharing.
- `security.memoryIsolation` "Memory isolation": default on. Harder to read memory. Does not stop administrator programs or targeted attack.

## Changes that need you
Lowering protection asks Windows Hello or unlock password. Setting changed in the file by another program: put back, notification. Not full prevention against programs under your account.
