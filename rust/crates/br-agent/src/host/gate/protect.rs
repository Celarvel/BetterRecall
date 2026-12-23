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
const MAX_COMMAND_LINE: usize = 32_767;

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

const REG_TOOL_WORDS: &[&str] = &[
    "reg.exe", "reg add", "reg delete", "reg import", "reg load", "reg restore", "reg copy", "reg save", "reg unload",
];

const RUNS_VALUES_ANY: &[&str] = &[
    "expandstring", "invokescript", "invokecommand", "executioncontext", "scriptblock", "runspace", "invoke(",
    "invokereturnasis", "invokeverb", "start-process", "diagnostics.process", "process]", "invoke-item", "start-job",
    "import-module", "new-module", "function:", "alias:", "set-alias", "new-alias", ".exe", ".ps1", ".psm1", ".psd1",
    ".bat", ".cmd", ".vbs",
];

const RUNS_VALUES_WORDS: &[&str] = &["saps", "start", "ii", "ipmo", "nmo", "sajb", "sal", "nal"];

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

pub fn is_shell_program(path: &str) -> bool {
    let lower = path.trim().trim_matches('"').to_ascii_lowercase().replace('/', "\\");
    let name = lower.rsplit('\\').next().unwrap_or(&lower).trim_end_matches(['.', ' ', '"']);
    SHELL_WORDS.contains(&name)
}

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
        scan_text(&normalize(text)).or_else(|| scan_text(&normalize(&join_concat(text))))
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

    pub fn powershell_step(
        file: Option<&str>,
        command: Option<&str>,
        args: &[String],
        own_args: &[String],
        data_home: &Path,
    ) -> Option<&'static str> {
        let text = match (file, command) {
            (Some(f), _) => {
                if let Some(r) = Self::powershell_text(f) {
                    return Some(r);
                }
                match read_capped(Path::new(f)) {
                    Some(t) => t,
                    None => return Some(REASON_UNREADABLE),
                }
            }
            (None, Some(c)) => c.to_string(),
            (None, None) => return None,
        };
        // PRIVACY: values filled into args reach the script as strings after -File, so they are not scanned as code, unless the script can run a value; they never name BetterRecall's folders or reg.exe.
        Self::powershell_text(&text)
            .or_else(|| Self::args(own_args))
            .or_else(|| if runs_values(&text) { Self::args(args) } else { None })
            .or_else(|| Self::filled(args, data_home))
    }

    fn filled(args: &[String], data_home: &Path) -> Option<&'static str> {
        if args.iter().any(|a| a.contains('\0')) {
            return Some(REASON_HIDDEN);
        }
        if args.is_empty() {
            return None;
        }
        if let Some(r) = names_protected(&args.join(" ")) {
            return Some(r);
        }
        let mut homes = path_forms(data_home);
        if let Some(dir) = std::env::current_exe().ok().as_deref().and_then(Path::parent) {
            homes.extend(path_forms(dir));
        }
        args.iter()
            .flat_map(|a| value_forms(a))
            .find_map(|v| names_protected(&v).or_else(|| names_home(&v, &homes).then_some(REASON_BETTERRECALL)))
    }

    pub fn program(path: &str, args: &[String]) -> Option<&'static str> {
        let lower = path.to_ascii_lowercase().replace('/', "\\");
        if lower.contains("\\betterrecall\\") {
            return Some(REASON_BETTERRECALL);
        }
        let name = lower.rsplit('\\').next().unwrap_or(&lower).trim_end_matches(['.', ' ']);
        if let Some((_, reason)) = BLOCKED_PROGRAMS.iter().find(|(n, _)| *n == name) {
            return Some(reason);
        }
        if name.ends_with(".cmd") || name.ends_with(".bat") {
            return Some(REASON_SHELL);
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
        let homes = path_forms(data_home);
        for p in path_forms(path) {
            for home in &homes {
                if !home.is_empty() && (p == *home || p.starts_with(&format!("{home}\\"))) {
                    return Some(REASON_BETTERRECALL);
                }
            }
            if p.contains("\\betterrecall\\") || p.ends_with("\\betterrecall") {
                return Some(REASON_BETTERRECALL);
            }
        }
        None
    }
}

pub(crate) fn is_ps_dash(c: char) -> bool {
    matches!(c, '-' | '\u{2013}' | '\u{2014}' | '\u{2015}')
}

fn runs_values(text: &str) -> bool {
    let chars: Vec<char> = text
        .chars()
        .map(|c| match c {
            '\u{2018}'..='\u{201B}' => '\'',
            '\u{201C}'..='\u{201E}' => '"',
            c if is_ps_dash(c) => '-',
            c => c,
        })
        .collect();
    let operator = chars.iter().enumerate().any(|(i, &c)| {
        let boundary = i == 0 || {
            let p = chars[i - 1];
            !p.is_alphanumeric() && !matches!(p, '_' | '.' | ')' | ']' | '}' | '\'' | '"')
        };
        match c {
            '&' => i == 0 || !chars[i - 1].is_alphanumeric(),
            '.' => boundary && chars.get(i + 1).is_none_or(|n| !n.is_alphanumeric() && !matches!(n, '\\' | '/' | '.')),
            _ => false,
        }
    });
    let text: String = chars.iter().collect();
    operator
        || [normalize(&text), normalize(&join_concat(&text))]
            .iter()
            .any(|t| any_sub(t, RUNS_VALUES_ANY) || any_word(t, RUNS_VALUES_WORDS))
}

fn value_forms(value: &str) -> Vec<String> {
    let mut out = vec![value.to_string()];
    let mut push = |v: String| {
        if !out.contains(&v) {
            out.push(v);
        }
    };
    let expanded = expand_env(value);
    let mut v = expanded.trim_matches(|c: char| c.is_whitespace() || c == '"' || c == '\'');
    if v.starts_with(is_ps_dash)
        && let Some((_, rest)) = v.split_once(':')
    {
        v = rest;
    }
    if let Some((_, rest)) = v.rsplit_once("::") {
        v = rest;
    }
    if v.get(..8).is_some_and(|s| s.eq_ignore_ascii_case("file:///")) {
        v = &v[8..];
    }
    if v.starts_with("~\\") || v.starts_with("~/") {
        push(format!("{}{}", std::env::var("USERPROFILE").unwrap_or_default(), &v[1..]));
    }
    push(v.to_string());
    push(expanded);
    out
}

fn expand_env(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(i) = rest.find(['%', '$']) {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let starts = |p: &str| rest.get(..p.len()).is_some_and(|s| s.eq_ignore_ascii_case(p));
        let (name, used) = if starts("%") {
            let n = rest[1..].find('%').map_or("", |e| &rest[1..1 + e]);
            (n, n.len() + 2)
        } else if starts("${env:") {
            let n = rest[6..].find('}').map_or("", |e| &rest[6..6 + e]);
            (n, n.len() + 7)
        } else if starts("$env:") {
            let n = &rest[5..];
            let n = &n[..n.find(|c: char| !c.is_alphanumeric() && c != '_').unwrap_or(n.len())];
            (n, n.len() + 5)
        } else {
            ("", 0)
        };
        match (!name.is_empty()).then(|| std::env::var_os(name)).flatten() {
            Some(v) => {
                out.push_str(&v.to_string_lossy());
                rest = &rest[used..];
            }
            None => {
                out.push_str(&rest[..1]);
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn names_protected(value: &str) -> Option<&'static str> {
    let texts = [normalize(value), normalize(&join_concat(value))];
    if texts.iter().any(|t| names_betterrecall(t)) {
        return Some(REASON_BETTERRECALL);
    }
    if texts.iter().any(|t| any_word(t, REG_TOOL_WORDS)) {
        return Some(REASON_REGISTRY);
    }
    let t = &texts[0];
    let is_sep = |c: char| c == '\\' || c == '/';
    let bare = |s: &str| s.trim_matches(['.', ' ']).to_string();
    if bare(t.rsplit(is_sep).next().unwrap_or(t)) == "reg" {
        return Some(REASON_REGISTRY);
    }
    for word in t.split(|c: char| is_sep(c) || matches!(c, ' ' | ':' | ';' | ',' | '|' | '=' | '(' | ')')) {
        let word = word.trim_end_matches('.');
        if word == "reg.exe" {
            return Some(REASON_REGISTRY);
        }
        if is_betterrecall_short_name(word) {
            return Some(REASON_BETTERRECALL);
        }
    }
    let wild = |part: &str| {
        part.contains(['*', '?', '['])
            && part.contains(|c: char| c.is_ascii_alphabetic())
            && super::expr::glob_match(&fold_char_classes(&bare(part)), "betterrecall", true)
    };
    (t.contains(is_sep) && t.split(is_sep).any(wild)).then_some(REASON_BETTERRECALL)
}

fn fold_char_classes(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len());
    let mut rest = pattern;
    while let Some(i) = rest.find('[') {
        let Some(e) = rest[i..].find(']') else { break };
        out.push_str(&rest[..i]);
        out.push('?');
        rest = &rest[i + e + 1..];
    }
    out.push_str(rest);
    out
}

fn is_betterrecall_short_name(word: &str) -> bool {
    let Some((stem, tail)) = word.split_once('~') else {
        return false;
    };
    let number = tail.split('.').next().unwrap_or(tail);
    let hashed = |s: &str| s.len() == 6 && s.starts_with("be") && s[2..].chars().all(|c| c.is_ascii_hexdigit());
    !number.is_empty()
        && number.chars().all(|c| c.is_ascii_digit())
        && ((stem.len() >= 4 && "better".starts_with(stem)) || (stem.is_ascii() && hashed(stem)))
}

fn names_home(value: &str, homes: &[String]) -> bool {
    let v = value.replace('/', "\\");
    let device = v.strip_prefix(r"\\?\").or_else(|| v.strip_prefix(r"\\.\"));
    let plain = device.unwrap_or(&v);
    let on_drive = plain.as_bytes().get(1) == Some(&b':');
    let share = v.starts_with(r"\\") && !on_drive;
    let mut keys = vec![lexical_key(plain)];
    // PRIVACY: a value from outside never makes the agent open a network path or a device: only plain local paths are looked up on disk.
    let can_start = value.chars().count() < MAX_COMMAND_LINE;
    if can_start && !share && (on_drive || plain.contains('\\')) && !plain.contains(['?', '*']) && !super::engine::on_network_drive(plain) {
        keys = path_forms(Path::new(plain));
    }
    let names = |key: &str, dir: &str| {
        key.match_indices(dir)
            .any(|(i, _)| key[i + dir.len()..].chars().next().is_none_or(|c| !c.is_alphanumeric() && c != '_' && c != '-'))
    };
    homes.iter().any(|home| {
        let dir = if share { home.split_once(':').map_or(home.as_str(), |(_, d)| d) } else { home };
        dir.len() > 2 && keys.iter().any(|k| names(k, dir))
    })
}

fn path_forms(path: &Path) -> Vec<String> {
    let mut out = vec![lexical_key(&path.to_string_lossy())];
    let mut tail = Vec::new();
    let mut cur = path;
    loop {
        if let Ok(canon) = std::fs::canonicalize(cur) {
            let mut full = canon;
            for t in tail.iter().rev() {
                full.push(t);
            }
            let key = lexical_key(&full.to_string_lossy());
            if !out.contains(&key) {
                out.push(key);
            }
            break;
        }
        match (cur.parent(), cur.file_name()) {
            (Some(parent), Some(name)) => {
                tail.push(name.to_os_string());
                cur = parent;
            }
            _ => break,
        }
    }
    out
}

fn lexical_key(raw: &str) -> String {
    let s = raw.replace('/', "\\").to_ascii_lowercase();
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    let (prefix, rest) = match s.strip_prefix(r"\\") {
        Some(r) => (r"\\", r),
        None => ("", s),
    };
    let mut parts: Vec<&str> = Vec::new();
    for comp in rest.split('\\') {
        match comp {
            "" | "." => {}
            ".." => {
                if parts.len() > 1 {
                    parts.pop();
                }
            }
            c => {
                let t = c.trim_end_matches(['.', ' ']);
                if !t.is_empty() {
                    parts.push(t);
                }
            }
        }
    }
    format!("{prefix}{}", parts.join("\\"))
}

fn names_betterrecall(t: &str) -> bool {
    any_sub(t, BETTERRECALL_ANY)
        || ends_in_betterrecall(t)
        || (has_word(t, "betterrecall") && (t.contains("localappdata") || t.contains("join-path")))
}

fn scan_text(t: &str) -> Option<&'static str> {
    if names_betterrecall(t) {
        return Some(REASON_BETTERRECALL);
    }
    if any_sub(t, REGISTRY_ANY) || any_word(t, REGISTRY_WORDS) {
        return Some(REASON_REGISTRY);
    }
    if any_sub(t, DEVICE_ANY) || any_word(t, DEVICE_WORDS) {
        return Some(REASON_DEVICE);
    }
    if any_sub(t, HIDDEN_ANY) || any_word(t, HIDDEN_WORDS) {
        return Some(REASON_HIDDEN);
    }
    if any_word(t, SHELL_WORDS) || t.contains("comspec") {
        return Some(REASON_SHELL);
    }
    None
}

fn join_concat(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let is_quote = |c: char| c == '\'' || c == '"';
    let skip_ws = |mut j: usize| {
        while j < chars.len() && chars[j].is_whitespace() {
            j += 1;
        }
        j
    };
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if is_quote(c) {
            let j = skip_ws(i + 1);
            if j < chars.len() && chars[j] == '+' {
                let k = skip_ws(j + 1);
                if k < chars.len() && is_quote(chars[k]) {
                    i = k + 1;
                    continue;
                }
            }
        }
        out.push(c);
        i += 1;
    }
    out
}

fn read_capped(path: &Path) -> Option<String> {
    use std::io::Read;
    let f = std::fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    f.take(SCRIPT_READ_LIMIT + 1).read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > SCRIPT_READ_LIMIT {
        return None;
    }
    let utf16 = |be: bool| {
        let units: Vec<u16> = buf[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| if be { u16::from_be_bytes(*c) } else { u16::from_le_bytes(*c) })
            .collect();
        String::from_utf16_lossy(&units)
    };
    let text = if buf.starts_with(&[0xFF, 0xFE]) {
        utf16(false)
    } else if buf.starts_with(&[0xFE, 0xFF]) {
        utf16(true)
    } else {
        let start = if buf.starts_with(&[0xEF, 0xBB, 0xBF]) { 3 } else { 0 };
        String::from_utf8_lossy(&buf[start..]).into_owned()
    };
    if text.contains('\0') {
        return None;
    }
    Some(text)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_path_folds_trailing_dots_and_parent_steps() {
        let _why = br_testwhy::why!("S18-2-04: write_path checked the raw path, so 'BetterRecall.\\' or 'Gate\\..\\..' got past protectSystem; it now checks the normalised and canonical forms");
        let home = Path::new(r"Q:\Users\x\AppData\Local\BetterRecall");
        let dot = Path::new(r"Q:\Users\x\AppData\Local\BetterRecall.\settings.json");
        let up = Path::new(r"Q:\Users\x\Gate\..\AppData\Local\Other\..\BetterRecall\x.txt");
        let other = Path::new(r"Q:\Users\x\Documents\out.txt");
        assert_eq!(ProtectScan::write_path(dot, home), Some(REASON_BETTERRECALL));
        assert_eq!(ProtectScan::write_path(up, home), Some(REASON_BETTERRECALL));
        assert_eq!(ProtectScan::write_path(other, home), None);
    }

    fn step(script: &str, own: &str, value: &str, home: &Path) -> Option<&'static str> {
        ProtectScan::powershell_step(None, Some(script), &[value.to_string()], &[own.to_string()], home)
    }

    #[test]
    fn filled_in_powershell_args_are_plain_text() {
        let _why = br_testwhy::why!("D-11: a window title such as 'How to use netsh' in args blocked the rule, because filled-in values were scanned as code; values that reach the script as strings are plain text, the user's own text and scripts that can run a value keep the full scan");
        let home = Path::new(r"Q:\data\br");
        let own = "{{ payload.title }}";
        for title in [
            "How to use netsh - Mozilla Firefox", "cmd - Google Search", "HKLM:\\Software", "iex $(calc) `\"'; powershell",
            "\u{201C}; Set-Service x; \u{201D}", "a\nschtasks /create\r\nb", "BetterRecall", "BetterRecall - Google Search",
            "50% of 100% $env: ${env: $", "regular", "Reg Dwight - Wikipedia", "Q:\\data\\brother\\a.txt", "",
        ] {
            assert_eq!(step("Add-Content log.txt $args[0]", own, title, home), None, "{title}");
        }
        let long = format!("netsh {}", "a\\".repeat(20_000));
        assert_eq!(step("Add-Content log.txt $args[0]", own, &long, home), None);
        assert_eq!(step("Add-Content log.txt $args[0]", "netsh", "netsh", home), Some(REASON_DEVICE), "typed by the user");
        assert_eq!(step("netsh $args[0]", own, "x", home), Some(REASON_DEVICE));
        for script in [
            "& $args[0] $args[1]", "&$args[0]", "if (1) {. $args[0]}", ". $args[0]", "x;.(gi $args[0])", "Start-Process $args[0]",
            "saps $args[0]", "Start\u{2013}Process $args[0]", "import\u{2014}module $args[0]", "$ExecutionContext.InvokeCommand.ExpandString($args[0])",
            "$e.('Expand' + 'String').Invoke($args[0])", "$function:f = $args[0]; f", "sal x $args[0]; x",
            "Set-Content a.ps1 $args[0]; .\\a.ps1", "tool.exe $args[0]", "ii $args[0]", "\u{2018}a\u{2019} | ForEach-Object { & $_ }",
        ] {
            assert_eq!(step(script, own, "netsh", home), Some(REASON_DEVICE), "{script}");
        }
        for script in ["Invoke-RestMethod \"https://h/?a=1&b=$($args[0])\"", "$args[0].Trim().Length", "1..3 | % { $_.ToString() }", "Get-Item .\\a.txt"] {
            assert!(!runs_values(script), "{script}");
        }
    }

    #[test]
    fn filled_in_values_never_name_betterrecall_or_reg() {
        let _why = br_testwhy::why!("D-11: filled-in PowerShell args are plain text, but a value may still not name BetterRecall's folders in any spelling, or reg.exe; ProtectScan::filled checks each value, its expanded form and its path on disk");
        let base = std::env::var("BR_TEST_TMP").map(std::path::PathBuf::from).unwrap_or_else(|_| std::env::temp_dir());
        let base = base.join(format!("filled-{}", std::process::id()));
        let home = base.join("my private data");
        std::fs::create_dir_all(&home).unwrap();
        let link = base.join("link");
        let linked = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&link).arg(&home).output().unwrap();
        assert!(linked.status.success());
        let h = home.to_string_lossy().into_owned();
        let script = "Remove-Item $args[0]";
        let hit = |v: &str| step(script, "{{ payload.text }}", v, &home);
        let no_drive = &h[2..];
        let own = [
            h.clone(), h.to_uppercase(), h.replace('\\', "/"), format!(r"\\?\{h}\store.db"), format!(r"\\.\{h}"), format!(r"//?/{h}"),
            format!(r"{h}.\x"), format!(r"{h}\..\MY PRIVATE DATA\x"), format!("see {h}; now"), format!("\"{h}\""), format!("FileSystem::{h}"),
            format!("-Path:{h}"), format!("file:///{}", h.replace('\\', "/")), format!(r"\\localhost\c${no_drive}"),
            format!(r"\\?\UNC\127.0.0.1\c${no_drive}\x"), format!(r"\\?\GLOBALROOT\Device\HarddiskVolume3{no_drive}"),
            link.join("x").to_string_lossy().into_owned(),
        ];
        for v in &own {
            assert_eq!(hit(v), Some(REASON_BETTERRECALL), "{v}");
        }
        for v in [
            r"C:\Users\x\AppData\Local\BetterRecall\store.db", "C:/Users/x/AppData\\Local/betterrecall", r"%LOCALAPPDATA%\BetterRecall",
            r"$env:LOCALAPPDATA\BetterRecall", r"${env:LocalAppData}/BETTERRECALL", "$env:LOCALAPPDATA BetterRecall", r"%LOCALAPPDATA%\BETTER~1",
            r"C:\x\better~2\a", r"C:\x\BE1F3C~1\a", r"C:\x\BETTE~12", r"\\?\C:\x\BetterRecall", r"~\AppData\Local\BetterRecall",
            r"C:\x\Better`Recall\a", r"C:\x\BetterRecall. \a", r"C:\x\Better*\a", r"C:\x\[b]etterrecal?", "C:\\x\\Better\"Recall\"\\a",
        ] {
            assert_eq!(hit(v), Some(REASON_BETTERRECALL), "{v}");
        }
        for v in ["reg.exe", "REG.EXE", "reg", "Reg ", r"C:\Windows\System32\reg.exe", "C:/Windows/System32/reg", "reg.exe.", "r`eg.exe add", "reg add HKCU"] {
            assert_eq!(hit(v), Some(REASON_REGISTRY), "{v}");
        }
        assert_eq!(hit("a\0b"), Some(REASON_HIDDEN), "NUL cuts the command line");
        assert_eq!(hit(&base.join("my private database").to_string_lossy()), None);
        // SAFETY: a name that only this test uses.
        unsafe { std::env::set_var("D11_HOME", &home) };
        for v in ["%D11_HOME%", "%d11_home%\\x", "$env:D11_HOME", "${env:D11_Home}\\x"] {
            assert_eq!(hit(v), Some(REASON_BETTERRECALL), "{v}");
        }
        std::fs::remove_dir(&link).unwrap();
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn utf16_be_script_is_scanned() {
        let _why = br_testwhy::why!("S18-2-05/S18-3-02: UTF-16BE .ps1 was read as UTF-8 with NULs so the scan saw nothing; read_capped decodes FE FF and refuses NUL text");
        let dir = std::path::PathBuf::from(std::env::var("BR_TEST_TMP").unwrap_or_else(|_| r"K:\scratch\br-test-tmp".to_string()))
            .join(format!("gate-protect-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let be = dir.join("be.ps1");
        let mut bytes = vec![0xFE, 0xFF];
        for u in "reg add HKCU\\Software\\X".encode_utf16() {
            bytes.extend_from_slice(&u.to_be_bytes());
        }
        std::fs::write(&be, &bytes).expect("write be");
        let nul = dir.join("nul.ps1");
        let mut raw = Vec::new();
        for u in "Get-Date".encode_utf16() {
            raw.extend_from_slice(&u.to_le_bytes());
        }
        std::fs::write(&nul, &raw).expect("write nul");
        let be_hit = ProtectScan::powershell_file(&be.to_string_lossy(), &[]);
        let nul_hit = ProtectScan::powershell_file(&nul.to_string_lossy(), &[]);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(be_hit, Some(REASON_REGISTRY));
        assert_eq!(nul_hit, Some(REASON_UNREADABLE));
    }

    #[test]
    fn string_building_and_batch_files_are_caught() {
        let _why = br_testwhy::why!("S18-LA-01: 'HK'+'CU:', Join-Path $env:LOCALAPPDATA BetterRecall, $env:ComSpec and .cmd/.bat program paths beat the protectSystem scan; joined literals and these forms are now flagged");
        assert_eq!(
            ProtectScan::powershell_text("Set-Item -Path ('HK' + 'CU:\\Software\\X') -Value 1"),
            Some(REASON_REGISTRY)
        );
        assert_eq!(
            ProtectScan::powershell_text("$p = Join-Path $env:LOCALAPPDATA BetterRecall"),
            Some(REASON_BETTERRECALL)
        );
        assert_eq!(ProtectScan::powershell_text("& $env:ComSpec /c dir"), Some(REASON_SHELL));
        assert_eq!(ProtectScan::program(r"C:\x\a.cmd", &[]), Some(REASON_SHELL));
        assert_eq!(ProtectScan::program(r"C:\x\a.BAT.", &[]), Some(REASON_SHELL));
        assert_eq!(ProtectScan::program(r"C:\x\tool.exe", &[]), None);
        assert_eq!(ProtectScan::powershell_text("Get-Date | Out-File out.txt"), None);
    }
}
