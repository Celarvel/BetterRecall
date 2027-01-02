// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! English texts the agent sends as they are, listed here so that they are in the catalogs and shown translated.

use std::fmt::Display;

use crate::i18n::trf;

const AGENT_TEXTS: &[&str] = &[
    "Text recognition timed out, so the image was not checked and is not sent. Try again.",
    "Text recognition is busy with other work, so the image was not checked and is not sent. Try again in a minute.",
    "Text recognition is starting, so the image was not checked and is not sent. Try again in a minute.",
    "Text recognition failed, so the image was not checked and is not sent. Try again.",
    "The image could not be read.",
    "The provider returned no text.",
    "The automatic backup was stopped several times. It is tried again every hour.",
    "The restored history did not open, so your history is as it was before.",
    "BetterRecall could not read its notes about a restore, so it started with the history that is complete. Nothing is recorded until you close this message.",
    "Enter the passphrase of the earlier history.",
    "The passphrase of the earlier history is wrong.",
    "Something was deleted at the last moment, so the restored history stays. Go back again to delete it in the earlier history too.",
    "The earlier history could not be brought back, so the restored history stays.",
    "The earlier history cannot be opened, so the restored history stays.",
    "The earlier history is not protected by a passphrase. Turn the passphrase off first, then go back.",
    "Settings, rules or the unlock password were changed at the last moment, so the restored history stays. Go back again.",
    "The restore could not be finished, so your history is as it was before.",
    "This is not a BetterRecall backup, or its first part is damaged.",
    "This backup was made by a newer version of BetterRecall. Update first.",
    "This backup is incomplete.",
    "This backup is damaged.",
    "This backup has database parts that BetterRecall does not make, so it is not restored.",
    "The password is wrong.",
    "This backup asks for more than BetterRecall allows.",
    "There is not enough free memory. Close other programs and try again.",
    "There is not enough free space.",
    "The backup folder was not found.",
    "Stopped.",
    "Stopped, because the history was deleted from or cleaned up.",
    "The history is busy. Try again in a few minutes.",
    "The backup took too long. Choose a folder on a faster drive.",
    "The backup folder does not answer.",
    "Too many wrong passwords. Try again in {0} seconds.",
    "The history is not open yet.",
    "The password must have 8 characters or more.",
    "No backup password is set.",
    "Choose a folder outside the BetterRecall data folder.",
    "Unknown interval.",
    "Set a password for automatic backups first.",
    "Choose a backup folder first.",
    "A backup or restore is running.",
    "Not ready yet. Try again.",
    "The backup file was not found.",
    "Restart BetterRecall first.",
    "Go back to the earlier history or delete it first.",
    "There is no earlier history to go back to.",
    "Windows does not allow access to the file or folder.",
    "The file could not be read or written.",
    "Something went wrong. The log has the details.",
    "Settings, rules or the unlock password were changed after the backup was read, so nothing was replaced. Restore the backup again.",
    "GitHub refused the request (rate limit). Try again later.",
    "No internet connection.",
    "This build cannot verify updates (it was built without the release key).",
    "This is an evaluation build, so updates are off. Install a release to get updates.",
    "No update release found.",
    "No newer update is available.",
    "Update {0} did not change the installed version ({1}).",
    "Update could not be installed (setup exit code {0}).",
    "Setup ended before the update was installed.",
    "The history could not be opened.",
    "The screen could not be captured.",
    "Text recognition does not work.",
    "The start of the installation could not be saved: {0}",
    "Update is already being installed.",
    "Could not prepare updates folder: {0}",
    "Could not create update folder: {0}",
    "Could not write update manifest: {0}",
    "No downloaded update is ready to install.",
    "Downloaded update is not newer than the installed version.",
    "Downloaded update manifest is missing.",
    "Downloaded update signature is missing.",
    "Downloaded update manifest exceeds size limit.",
    "Update verification failed: {0}",
    "Update manifest version is invalid.",
    "The downloaded update is not the expected version, or it is not newer than the installed version.",
    "Update manifest installer metadata is invalid.",
    "Downloaded installer could not be opened.",
    "Downloaded installer failed verification.",
    "Could not start the installer: {0}",
    "Invalid installed version.",
    "Trust root verification failed: {0}",
    "Release feed could not be parsed.",
    "Release is missing {0}.",
    "Download failed (HTTP {0}).",
    "Not enough free disk space.",
    "Download cancelled.",
    "Transfer or disk error while downloading update.",
    "Invalid update data: {0}",
    "Another download is writing this file.",
    "A file of the download is in use.",
    "An update download is already running.",
    "BetterRecall is installing an urgent update. Try again in a minute.",
    "A model download is running.",
    "Search",
    "Text search (BetterRecall Lite)",
    "Explicit-image filter",
    "Explicit-text filter",
    "On-screen text",
    "Redaction of names, addresses and other personal data",
    "NPU image search fallback",
    "Audio transcription",
    "Audio transcription (smaller, CPU-friendly)",
    "Audio transcription (smallest)",
    "Speech detection for transcription",
    "Accessibility binary integrity",
    "Image File Execution Options debugger",
    "Winlogon shell and logon hooks",
    "AppInit_DLLs and AppCertDlls",
    "LSA authentication and security packages",
    "Services that run as LocalSystem",
    "Scheduled tasks that run as SYSTEM",
    "WMI command line event consumers",
    "NetSh helper DLLs",
    "Print port monitor DLLs",
    "Built-in Administrator and Guest accounts",
    "Password requirement of local administrators",
    "User Account Control settings",
    "WDigest credential caching",
    "LSA Protection (RunAsPPL)",
    "Microsoft Defender real-time or tamper protection",
    "Windows Firewall profiles",
    "Network Level Authentication for Remote Desktop",
    "SMBv1 protocol",
    "UEFI Secure Boot",
    "Windows build support and update freshness",
    "Hosts file entries for updates, Hugging Face and GitHub",
    "unknown check",
    "time limit reached",
    "firmware type unknown",
    "no Windows Update history found",
    "access denied: {0}",
    "unavailable: {0}",
    "read error: {0}",
    "Part of this check could not be read",
    "Accessibility tool missing: {0}",
    "{0} is not present (common on Lite or debloated Windows builds)",
    "Missing accessibility tools are normal on Lite/debloated Windows builds. If unexpected, run `sfc /scannow` from an elevated prompt.",
    "Unsigned accessibility binary: {0}",
    "{0} has no valid Microsoft signature",
    "Run `sfc /scanfile=<path>` from an elevated Command Prompt to restore the Windows binary.",
    "Non-Microsoft accessibility binary: {0}",
    "{0} is signed by '{1}' instead of Microsoft",
    "Replaced accessibility binary: {0}",
    "{0} has OriginalFilename '{1}' (expected '{2}')",
    "Run `sfc /scanfile=<path>` from an elevated Command Prompt to restore the original Windows binary.",
    "IFEO Debugger set on {0}",
    "Delete the Debugger value under the Image File Execution Options key for this executable.",
    "SilentProcessExit MonitorProcess set on {0}",
    "Delete the MonitorProcess value under the SilentProcessExit key for this executable.",
    "Winlogon Shell modified",
    "Set HKLM\\SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\Winlogon\\Shell back to explorer.exe.",
    "Winlogon Userinit modified",
    "Set HKLM\\SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\Winlogon\\Userinit back to this value, including the comma at its end: C:\\Windows\\system32\\userinit.exe,",
    "Winlogon TaskMan hook present",
    "Remove HKLM\\SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\Winlogon\\TaskMan.",
    "AppInit_DLLs injection enabled",
    "Clear AppInit_DLLs and set LoadAppInit_DLLs to 0.",
    "AppCertDlls entry present: {0}",
    "Remove unexpected values under HKLM\\SYSTEM\\CurrentControlSet\\Control\\Session Manager\\AppCertDlls.",
    "Suspicious LocalSystem service: {0}",
    "Service '{0}' ({1}) runs: {2}",
    "Inspect and disable the suspicious service in Services (services.msc).",
    "Suspicious SYSTEM scheduled task: {0}",
    "Task '{0}' ({1}) runs: {2}",
    "Inspect and disable the task in Task Scheduler (taskschd.msc).",
    "WMI CommandLineEventConsumer present: {0}",
    "A WMI consumer cannot be turned off without deleting it. In an elevated PowerShell, list consumers with `Get-CimInstance -Namespace root/subscription -ClassName CommandLineEventConsumer`, check the command, then remove the consumer, its `__FilterToConsumerBinding` and its `__EventFilter` with `Remove-CimInstance` if you do not know it.",
    "Local account '{0}' (RID {1}) is enabled",
    "Disable the built-in Administrator/Guest account in Local Users and Groups or `net user <name> /active:no`.",
    "Admin account does not require a password: {0}",
    "Enabled local administrator '{0}' (RID {1}) has UF_PASSWD_NOTREQD set",
    "Set a strong password on the account and run `net user <name> /passwordreq:yes` from an elevated prompt.",
    "User Account Control (EnableLUA) is off",
    "Enable User Account Control in Control Panel (requires a restart).",
    "UAC admin elevation prompt is off",
    "Raise User Account Control settings so elevation always prompts for consent.",
    "WDigest plaintext password caching is enabled",
    "Set HKLM\\SYSTEM\\CurrentControlSet\\Control\\SecurityProviders\\WDigest\\UseLogonCredential to 0.",
    "LSA Protection (RunAsPPL) is off",
    "Enable Local Security Authority protection in Windows Security > Device security > Core isolation.",
    "Microsoft Defender real-time protection is off",
    "Open Windows Security > Virus & threat protection > Manage settings and turn Real-time protection on.",
    "Microsoft Defender Tamper Protection is off",
    "Open Windows Security > Virus & threat protection > Manage settings and turn Tamper Protection on.",
    "Windows Firewall {0} profile is off",
    "Firewall profile '{0}' is disabled",
    "Turn on Windows Defender Firewall for all network profiles in Windows Security.",
    "Remote Desktop enabled without Network Level Authentication",
    "Require Network Level Authentication in Settings > System > Remote Desktop, or turn Remote Desktop off.",
    "SMBv1 server protocol is enabled",
    "Disable the SMB 1.0/CIFS File Sharing Support Windows feature and set LanmanServer\\Parameters\\SMB1 to 0.",
    "SMBv1 client driver (mrxsmb10) is enabled",
    "Turn off the SMB 1.0/CIFS Client Windows feature in Windows Features and restart.",
    "UEFI Secure Boot is disabled",
    "Enable Secure Boot in your PC's UEFI firmware settings.",
    "Windows build {0} is out of support",
    "Windows build {0} ({1}, {2}) reached end of support on {3}",
    "Windows build {0} ({1}) is a legacy version no longer receiving security updates",
    "Upgrade to a supported Windows release through Windows Update.",
    "Upgrade to a supported Windows 10/11 release.",
    "No Windows update installed in {0} days",
    "No Windows update installed since {0} (over {1} days ago)",
    "Open Settings > Windows Update and install available security updates.",
    "Hosts file redirects {0}",
    "hosts maps '{0}' to {1}",
    "Remove the entry from C:\\Windows\\System32\\drivers\\etc\\hosts using an elevated editor.",
    "Inspect and remove the untrusted Winlogon\\Notify subkey.",
    "Remove the untrusted DLL name from the Control\\Lsa package list and restart Windows.",
    "Verify whether this third-party LSA package is expected; remove it from Control\\Lsa if not.",
    "Review HKLM\\SOFTWARE\\Microsoft\\NetSh and remove unexpected helper entries.",
    "Verify whether this printer port monitor is from a trusted printer driver; remove if unknown.",
];

const COMPOSED_TEXTS: &[&str] = &[
    "Built-in Administrator account is enabled",
    "Built-in Guest account is enabled",
    "Unsigned Winlogon Notify DLL: {0}",
    "Non-Microsoft Winlogon Notify DLL: {0}",
    "Unsigned LSA package: {0}",
    "Non-Microsoft LSA package: {0}",
    "Unsigned NetSh helper DLL: {0}",
    "Non-Microsoft NetSh helper DLL: {0}",
    "Unsigned print port monitor: {0}",
    "Non-Microsoft print port monitor: {0}",
];

fn args_of<'a>(template: &str, raw: &'a str) -> Option<Vec<&'a str>> {
    let mut parts = template.split('{');
    let mut rest = raw.strip_prefix(parts.next()?)?;
    let mut args = Vec::new();
    let mut parts = parts.peekable();
    while let Some(part) = parts.next() {
        let (_, text) = part.split_once('}')?;
        let end = match (parts.peek().is_none(), text.is_empty()) {
            (true, _) => rest.strip_suffix(text)?.len(),
            (false, _) => rest.find(text)?,
        };
        args.push(&rest[..end]);
        rest = &rest[end + text.len()..];
    }
    rest.is_empty().then_some(args)
}

pub fn agent_text(raw: &str) -> String {
    AGENT_TEXTS
        .iter()
        .chain(COMPOSED_TEXTS)
        .find_map(|t| {
            let args = args_of(t, raw)?;
            let args: Vec<&dyn Display> = args.iter().map(|a| a as &dyn Display).collect();
            Some(trf(t, &args))
        })
        .unwrap_or_else(|| raw.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn without_names(text: &str) -> String {
        let mut out = String::new();
        let mut rest = text;
        while let Some((before, after)) = rest.split_once('{') {
            out.push_str(before);
            out.push('{');
            rest = match after.split_once('}') {
                Some((name, tail)) if !name.contains(['{', '\n', '"']) => {
                    out.push('}');
                    tail
                }
                _ => after,
            };
        }
        out + rest
    }

    #[test]
    fn texts_match_the_agent_h16() {
        let _why = br_testwhy::why!("s21 H16: model descriptions, update errors and OS Integrity texts came from the agent in English and were shown untranslated; a text changed in the agent only would fall back to English again");
        let agent = concat!(
            include_str!("../../br-agent/src/host/update.rs"),
            include_str!("../../br-agent/src/host/agent_host/updates.rs"),
            include_str!("../../br-agent/src/host/models.rs"),
            include_str!("../../br-core/src/ipc/command_processor.rs"),
            include_str!("../../br-core/src/ipc/command_processor/backup.rs"),
            include_str!("../../br-core/src/backup/mod.rs"),
            include_str!("../../br-core/src/backup/restore.rs"),
            include_str!("../../br-core/src/backup/service.rs"),
            include_str!("../../br-osintegrity/src/checks.rs"),
            include_str!("../../br-osintegrity/src/provider.rs"),
            include_str!("../../br-agent/src/privacy/describe_redactor.rs"),
            include_str!("../../br-core/src/ai/cloud_describer.rs")
        );
        let agent = without_names(agent).replace("\\\\", "\\");
        for t in AGENT_TEXTS {
            assert!(agent.contains(&format!("\"{}\"", without_names(t))), "{t}");
        }
        for t in COMPOSED_TEXTS {
            let kind = t.trim_start_matches("Unsigned ").trim_start_matches("Non-Microsoft ");
            let kind = kind.trim_end_matches(": {0}").trim_end_matches(" account is enabled");
            assert!(agent.contains(&format!("\"{kind}\"")), "{t}");
        }
        assert_eq!(agent_text("some other text"), "some other text");
    }

    #[test]
    fn values_in_agent_texts_are_kept_h16() {
        let _why = br_testwhy::why!("0.8.0 H16 rest: texts with a value (file, count, exit code) were never found in the catalog; the window finds the text and puts the values back");
        let args = |t, raw| args_of(t, raw);
        assert_eq!(args("Update {0} did not change the installed version ({1}).", "Update 0.8.1 did not change the installed version (0.8.0)."), Some(vec!["0.8.1", "0.8.0"]));
        assert_eq!(args("{0} has no valid Microsoft signature", r"C:\Windows\osk.exe has no valid Microsoft signature"), Some(vec![r"C:\Windows\osk.exe"]));
        assert_eq!(args("No internet connection.", "No internet connection. Really."), None);
        assert_eq!(args("Release is missing {0}.", "Release is missing update.sig.json."), Some(vec!["update.sig.json"]));
        for raw in ["Service 'a' (b) runs: c {0}", "Windows Firewall Public profile is off", "Built-in Guest account is enabled"] {
            assert_eq!(agent_text(raw), crate::i18n::tr(raw));
        }
    }
}
