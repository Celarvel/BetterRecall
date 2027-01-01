---
title: Lock, password and encryption
group: Privacy and security
order: 240
summary: How your history is protected, what the protection can't do, and how to get back in.
asks: can someone else on this PC see my history | #when-it-locks-again it locks too often | #what-this-does-and-does-not-protect what if my laptop gets stolen | #unlock open it without Windows Hello | #the-encryption-key what is the TPM for | how safe is my data
settings: security
keys: security.excludeOwnWindows, security.requireUnlock, security.foregroundRelockMin, security.backgroundRelockMin, security.unlockTimeoutMin, security.lockOnSessionLock, security.memoryIsolation, security.keyProtection, security.unlockMethod
related: recovery, bypass, programs, os-integrity, delete
---
Your history is encrypted on this PC. To read it, you unlock BetterRecall with Windows Hello or a password.

## What this does and does not protect

It protects your history when somebody steals the drive, and from other accounts on this PC. It does not stop malware that runs under your own Windows account while you are signed in, and it does not stop a program with administrator rights.

## Unlock

- **Require unlock to view history**: on by default. When it is off, anyone at your unlocked PC can search your history.
- **Unlock method**: Windows Hello, or a password of 6 to 256 characters. A password is less safe than Windows Hello, because anyone who learns it can open your history on this PC. After wrong passwords you have to wait.

Set a password if Windows Hello is not set up. Until then, anyone who uses your Windows account can set one.

## When it locks again

- **Relock while open after**: time without mouse or keyboard while a BetterRecall window is open. The default is 30 minutes.
- **Relock after closing or minimizing**: the default is at once.
- **Lock the history when Windows is locked**: on by default.
- **Lock scripts and AI apps after (minutes)** (Settings > IPC and MCP): how long AI apps and scripts can read after an unlock. This holds when "Keep scripts, MCP and Recall Gate working while BetterRecall locks itself" is off. With that switch on, its end only stops running requests and ends "Allow for 15 minutes".

That switch is on by default. So when BetterRecall locks itself, programs that you allowed can go on reading. The Lock button and the panic key always stop them. See [Scripts and other programs](programs.md).

## The encryption key

**Key protection** sets how the key of your history is protected:

- Automatic uses the security chip of the PC (TPM) when there is one.
- TPM always uses the chip.
- Passphrase: BetterRecall asks for it each time it starts. It has 8 to 1024 characters and is not the same as the unlock password.
- Windows (DPAPI): Windows protects the key. Anyone who is signed in to your Windows account could open the history.

Without a TPM there is no security guarantee. A passphrase is the strongest choice then.

A key in the TPM or in Windows works only on this PC. It is lost when the TPM is cleared or Windows is installed again. Create a recovery code before that happens. See [Recovery code and forgotten passwords](recovery.md).

## Windows and memory

- **Hide BetterRecall windows from capture**: other programs see these windows as empty in screenshots and screen sharing.
- **Memory isolation**: makes it harder for other programs to read the memory of BetterRecall. It does not stop programs with administrator rights, or a program written to attack BetterRecall.

## Changes that need you

A change that lowers your protection asks for Windows Hello or your unlock password. If another program changes such a setting in the settings file, BetterRecall puts it back and tells you. This makes tampering harder and visible. It can't fully prevent it for a program that runs under your account.
