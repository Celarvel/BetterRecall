// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Recall Gate system protection (`gate.protectSystem`): finds PowerShell, program and file-write actions that would change the registry, Windows or device settings, or BetterRecall settings and data.

use std::path::Path;

pub(crate) const REASON_REGISTRY: &str = "changes the registry";
pub(crate) const REASON_DEVICE: &str = "changes Windows or device settings";
pub(crate) const REASON_BETTERRECALL: &str = "changes BetterRecall settings or data";
pub(crate) const REASON_HIDDEN: &str = "hides what it runs";
pub(crate) const REASON_SHELL: &str = "starts another shell or script host";
pub(crate) const REASON_UNREADABLE: &str = "its script can't be read to check it";

const SCRIPT_READ_LIMIT: u64 = 1024 * 1024;

const REGISTRY_ANY: &[&str] = &[
    "hklm:",
    "hkcu:",
    "hkcr:",
    "hku:",
    "hkcc:",
    "hklm\\",
    "hkcu\\",
    "hkcr\\",
    "hkcc\\",
    "registry::",
    "hkey_local_machine",
    "hkey_current_user",
    "hkey_classes_root",
    "hkey_users",
    "hkey_current_config",
    "set-itemproperty",
    "new-itemproperty",
    "remove-itemproperty",
    "rename-itemproperty",
    "copy-itemproperty",
    "move-itemproperty",
    "clear-itemproperty",
    "microsoft.win32.registry",
    "[registry]",
    "stdregprov",
    ".regwrite",
    ".regdelete",
];

const REGISTRY_WORDS: &[&str] = &[
    "reg.exe", "regedit", "regedit.exe", "regedt32", "regini", "regini.exe", "reg add", "reg delete",
    "reg import", "reg load", "reg restore", "reg copy", "reg save", "reg unload",
];

const DEVICE_ANY: &[&str] = &[
    "set-mppreference",
    "add-mppreference",
    "remove-mppreference",
    "set-service",
    "new-service",
    "remove-service",
    "set-netfirewall",
    "new-netfirewallrule",
    "remove-netfirewallrule",
    "enable-netfirewallrule",
    "disable-netfirewallrule",
    "set-executionpolicy",
    "set-date",
    "set-timezone",
    "disable-computerrestore",
    "enable-computerrestore",
    "set-netadapter",
    "enable-netadapter",
    "disable-netadapter",
    "set-netipaddress",
    "new-netipaddress",
    "remove-netipaddress",
    "set-netipinterface",
    "set-dnsclient",
    "set-netconnectionprofile",
    "enable-windowsoptionalfeature",
    "disable-windowsoptionalfeature",
    "set-ciminstance",
    "invoke-cimmethod",
    "invoke-wmimethod",
    "set-wmiinstance",
    "register-scheduledtask",
    "set-scheduledtask",
    "unregister-scheduledtask",
    "set-localuser",
    "new-localuser",
    "remove-localuser",
    "enable-localuser",
    "disable-localuser",
    "add-localgroupmember",
    "remove-localgroupmember",
    "set-winsystemlocale",
    "set-culture",
    "set-winuserlanguagelist",
    "set-winhomelocation",
    "set-processmitigation",
    "set-smbserverconfiguration",
    "set-smbclientconfiguration",
    "enable-bitlocker",
    "disable-bitlocker",
    "set-disk",
    "format-volume",
    "clear-disk",
    "initialize-disk",
    "set-partition",
    "-verb runas",
];

const DEVICE_WORDS: &[&str] = &[
    "netsh", "netsh.exe", "bcdedit", "bcdedit.exe", "powercfg", "powercfg.exe", "sc.exe", "sc config",
    "sc create", "sc delete", "sc stop", "sc failure", "dism", "dism.exe", "wmic", "wmic.exe", "schtasks",
    "schtasks.exe", "secedit", "secedit.exe", "auditpol", "auditpol.exe", "gpupdate", "gpupdate.exe",
    "tzutil", "tzutil.exe", "manage-bde", "manage-bde.exe", "diskpart", "diskpart.exe", "mountvol",
    "mountvol.exe", "runas", "runas.exe", "net user", "net localgroup", "net stop", "net start",
    "net share",
];

const BETTERRECALL_ANY: &[&str] = &["betterrecall\\", "betterrecall/"];

const HIDDEN_ANY: &[&str] = &[
    "-encodedcommand",
    "frombase64string",
    "invoke-expression",
    "[scriptblock]::create",
    "add-type",
    "[char]",
    "invoke-command",
    "-comobject",
    "wscript.shell",
    "shell.application",
    "[reflection.assembly]",
    "[system.reflection.assembly]",
];

const HIDDEN_WORDS: &[&str] = &["iex", "-enc", "-ec"];

const SHELL_WORDS: &[&str] = &[
    "cmd", "cmd.exe", "powershell", "powershell.exe", "pwsh", "pwsh.exe", "powershell_ise.exe", "wscript",
    "wscript.exe", "cscript", "cscript.exe", "mshta", "mshta.exe", "regsvr32", "regsvr32.exe", "rundll32",
    "rundll32.exe", "msiexec", "msiexec.exe", "installutil", "installutil.exe", "control.exe", "mmc",
    "mmc.exe", "bash.exe", "wsl", "wsl.exe",
];

const BLOCKED_PROGRAMS: &[(&str, &str)] = &[
    ("reg.exe", REASON_REGISTRY),
    ("regedit.exe", REASON_REGISTRY),
    ("regedt32.exe", REASON_REGISTRY),
    ("regini.exe", REASON_REGISTRY),
    ("sc.exe", REASON_DEVICE),
    ("netsh.exe", REASON_DEVICE),
    ("bcdedit.exe", REASON_DEVICE),
    ("powercfg.exe", REASON_DEVICE),
    ("wmic.exe", REASON_DEVICE),
    ("dism.exe", REASON_DEVICE),
    ("schtasks.exe", REASON_DEVICE),
    ("secedit.exe", REASON_DEVICE),
    ("auditpol.exe", REASON_DEVICE),
    ("gpupdate.exe", REASON_DEVICE),
    ("tzutil.exe", REASON_DEVICE),
    ("manage-bde.exe", REASON_DEVICE),
    ("diskpart.exe", REASON_DEVICE),
    ("mountvol.exe", REASON_DEVICE),
    ("net.exe", REASON_DEVICE),
    ("net1.exe", REASON_DEVICE),
    ("runas.exe", REASON_DEVICE),
    ("control.exe", REASON_DEVICE),
    ("mmc.exe", REASON_DEVICE),
    ("systemsettings.exe", REASON_DEVICE),
    ("cmd.exe", REASON_SHELL),
    ("powershell.exe", REASON_SHELL),
    ("powershell_ise.exe", REASON_SHELL),
    ("pwsh.exe", REASON_SHELL),
    ("wscript.exe", REASON_SHELL),
    ("cscript.exe", REASON_SHELL),
    ("mshta.exe", REASON_SHELL),
    ("regsvr32.exe", REASON_SHELL),
    ("rundll32.exe", REASON_SHELL),
    ("msiexec.exe", REASON_SHELL),
    ("installutil.exe", REASON_SHELL),
    ("bash.exe", REASON_SHELL),
    ("wsl.exe", REASON_SHELL),
];

pub(crate) struct ProtectScan;

impl ProtectScan {
    pub fn powershell_text(text: &str) -> Option<&'static str> {
        let t = normalize(text);
        if any_sub(&t, BETTERRECALL_ANY) || ends_in_betterrecall(&t) {
            return Some(REASON_BETTERRECALL);
        }
        if any_sub(&t, REGISTRY_ANY) || any_word(&t, REGISTRY_WORDS) {
            return Some(REASON_REGISTRY);
        }
        if any_sub(&t, DEVICE_ANY) || any_word(&t, DEVICE_WORDS) {
            return Some(REASON_DEVICE);
        }
        if any_sub(&t, HIDDEN_ANY) || any_word(&t, HIDDEN_WORDS) {
            return Some(REASON_HIDDEN);
        }
        if any_word(&t, SHELL_WORDS) {
            return Some(REASON_SHELL);
        }
        None
    }

    pub fn powershell_file(path: &str, args: &[String]) -> Option<&'static str> {
        if let Some(r) = Self::powershell_text(path) {
            return Some(r);
        }
        let text = match read_capped(Path::new(path)) {
            Some(t) => t,
            None => return Some(REASON_UNREADABLE),
        };
        Self::powershell_text(&text).or_else(|| Self::args(args))
    }

    pub fn program(path: &str, args: &[String]) -> Option<&'static str> {
        let lower = path.to_ascii_lowercase().replace('/', "\\");
        if lower.contains("\\betterrecall\\") {
            return Some(REASON_BETTERRECALL);
        }
        let name = lower.rsplit('\\').next().unwrap_or(&lower);
        if let Some((_, reason)) = BLOCKED_PROGRAMS.iter().find(|(n, _)| *n == name) {
            return Some(reason);
        }
        Self::args(args)
    }

    pub fn args(args: &[String]) -> Option<&'static str> {
        if args.is_empty() {
            return None;
        }
        Self::powershell_text(&args.join(" "))
    }

    pub fn write_path(path: &Path, data_home: &Path) -> Option<&'static str> {
        let p = path.to_string_lossy().to_ascii_lowercase().replace('/', "\\");
        let home = data_home.to_string_lossy().to_ascii_lowercase().replace('/', "\\");
        let home = home.trim_end_matches('\\');
        if !home.is_empty() && (p == home || p.starts_with(&format!("{home}\\"))) {
            return Some(REASON_BETTERRECALL);
        }
        if p.contains("\\betterrecall\\") || p.ends_with("\\betterrecall") {
            return Some(REASON_BETTERRECALL);
        }
        None
    }
}

fn read_capped(path: &Path) -> Option<String> {
    use std::io::Read;
    let f = std::fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    f.take(SCRIPT_READ_LIMIT + 1).read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > SCRIPT_READ_LIMIT {
        return None;
    }
    if buf.len() >= 2 && buf[0] == 0xFF && buf[1] == 0xFE {
        let units: Vec<u16> = buf[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        return Some(String::from_utf16_lossy(&units));
    }
    let start = if buf.starts_with(&[0xEF, 0xBB, 0xBF]) { 3 } else { 0 };
    Some(String::from_utf8_lossy(&buf[start..]).into_owned())
}

fn normalize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last_space = false;
    for c in text.chars() {
        if c == '`' || c == '^' || c == '"' || c == '\'' {
            continue;
        }
        if c.is_whitespace() {
            if !last_space {
                out.push(' ');
                last_space = true;
            }
            continue;
        }
        last_space = false;
        out.extend(c.to_lowercase());
    }
    out
}

fn ends_in_betterrecall(hay: &str) -> bool {
    for sep in ["\\betterrecall", "/betterrecall"] {
        let mut from = 0;
        while let Some(pos) = hay[from..].find(sep) {
            let end = from + pos + sep.len();
            let rest = &hay[end..];
            let next = rest.chars().next();
            if !rest.starts_with(" gate") && next.is_none_or(|c| !c.is_ascii_alphanumeric()) {
                return true;
            }
            from = end;
        }
    }
    false
}

fn any_sub(hay: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| hay.contains(n))
}

fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.'
}

fn has_word(hay: &str, needle: &str) -> bool {
    let mut from = 0;
    while let Some(pos) = hay[from..].find(needle) {
        let start = from + pos;
        let end = start + needle.len();
        let before_ok = hay[..start].chars().next_back().is_none_or(|c| !is_word_char(c));
        let after_ok = hay[end..].chars().next().is_none_or(|c| !is_word_char(c));
        if before_ok && after_ok {
            return true;
        }
        from = start + needle.len().max(1);
        if from >= hay.len() {
            break;
        }
    }
    false
}

fn any_word(hay: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| has_word(hay, n))
}
