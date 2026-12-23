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
const ANY_CHAR: char = '\u{1}';
const MAX_LOOKUP_CHARS: usize = 1024;
const MAX_LOOKUP_PARTS: usize = 64;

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
    ".bat", ".cmd", ".vbs", "win32_process", "wmiclass",
];

const RUNS_VALUES_WORDS: &[&str] = &["saps", "start", "ii", "ipmo", "nmo", "sajb", "sal", "nal", "icim", "iwmi", "gwmi", "gcim"];

const PROGRAM_WORDS: &[&str] = &[
    "python", "pythonw", "py", "pyw", "node", "npm", "npx", "deno", "bun", "perl", "ruby", "php", "bash", "sh", "git", "gh",
    "ssh", "code", "winget", "wt", "conhost", "forfiles", "control", "explorer", "psexec", "yarn", "pnpm", "az", "tsc", "pip",
    "uv", "uvx", "dotnet", "java", "javaw", "docker", "lua", "go", "cargo", "make",
];

const HKCU_KEYS: &[&str] = &[
    r"software\betterrecall",
    r"software\microsoft\windows\currentversion\run",
    r"software\microsoft\windows\currentversion\runonce",
    r"software\microsoft\windows\currentversion\explorer\startupapproved\run",
    r"software\microsoft\windows\currentversion\uninstall\betterrecall",
];
const HKLM_KEYS: &[&str] = &[r"software\celarvel\betterrecall"];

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
        let runs = runs_values(&text);
        Self::powershell_text(&text)
            .or_else(|| Self::args(own_args))
            .or_else(|| if runs { Self::args(args) } else { None })
            .or_else(|| Self::filled(args, data_home, runs))
    }

    fn filled(args: &[String], data_home: &Path, runs: bool) -> Option<&'static str> {
        if args.iter().any(|a| a.contains('\0')) {
            return Some(REASON_HIDDEN);
        }
        if args.is_empty() {
            return None;
        }
        if let Some(r) = names_protected(&args.join(" "), runs) {
            return Some(r);
        }
        let mut homes = path_forms(data_home);
        if let Some(dir) = std::env::current_exe().ok().as_deref().and_then(Path::parent) {
            homes.extend(path_forms(dir));
        }
        args.iter()
            .flat_map(|a| value_forms(a))
            .find_map(|v| {
                names_protected(&v, runs)
                    .or_else(|| names_registry_key(&v).then_some(REASON_REGISTRY))
                    .or_else(|| names_home(&v, &homes).then_some(REASON_BETTERRECALL))
            })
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
        || starts_program(&text)
        || [normalize(&text), normalize(&join_concat(&text))]
            .iter()
            .any(|t| any_sub(t, RUNS_VALUES_ANY) || any_word(t, RUNS_VALUES_WORDS))
}

fn starts_program(text: &str) -> bool {
    let text = text.replace("`\r\n", " ").replace("`\n", " ").replace('`', "").to_lowercase();
    let has_foreach = text.contains("foreach");
    let mut rest = text.as_str();
    let (mut at_command, mut after_bracket) = (true, false);
    while let Some(c) = rest.chars().next() {
        let end = rest
            .find(|c: char| c.is_whitespace() || matches!(c, ';' | '|' | '(' | ')' | '{' | '}' | '=' | '<' | '>' | ',' | '&'))
            .unwrap_or(rest.len());
        if end == 0 {
            match c {
                '\n' | '\r' | ';' | '|' | '(' | '{' | '=' | '>' => (at_command, after_bracket) = (true, false),
                ')' | '}' => (at_command, after_bracket) = (true, true),
                ',' | '&' | '<' => at_command = false,
                _ => after_bracket = false,
            }
            rest = &rest[c.len_utf8()..];
            continue;
        }
        let word = rest[..end].replace(['\'', '"'], "");
        let is_key = rest[end..].trim_start_matches([' ', '\t']).starts_with('=');
        if at_command && !is_key && !matches!(c, '\'' | '"') {
            let name = word.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
            let is_path = word.contains(['\\', '/'])
                && word.contains(|c: char| c.is_alphabetic())
                && (c.is_alphanumeric() || matches!(c, '.' | '~' | '\\' | '/' | '_'));
            if PROGRAM_WORDS.contains(&name) || (is_path && !after_bracket) {
                return true;
            }
        }
        at_command = (at_command && matches!(word.as_str(), "return" | "throw" | "exit")) || (has_foreach && word == "in");
        after_bracket = false;
        rest = &rest[end..];
    }
    false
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

fn names_protected(value: &str, runs: bool) -> Option<&'static str> {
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
    let on_drive = |s: &str| s.as_bytes().first().is_some_and(u8::is_ascii_alphabetic) && s[1..].starts_with([':']) && s[2..].starts_with(is_sep);
    let root = t.trim_start();
    if (runs || t.contains('\\') || on_drive(root)) && bare(t.rsplit(is_sep).next().unwrap_or(t)) == "reg" {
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
    let rooted = on_drive(root) || root.contains("::") || [r"\\", "//?/", "//./"].iter().any(|p| root.starts_with(p));
    let wild = |part: &str| {
        part.contains(['*', '?', '['])
            && part.contains(|c: char| c.is_ascii_alphabetic())
            && wildcard_letters(&bare(part), "betterrecall").is_some_and(|letters| rooted || letters >= 4)
    };
    let t = if rooted { &normalize(&fold_unclear_classes(value)) } else { t };
    (t.contains(is_sep) && t.split(is_sep).any(wild)).then_some(REASON_BETTERRECALL)
}

fn fold_unclear_classes(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(i) = rest.find('[') {
        out.push_str(&rest[..=i]);
        rest = &rest[i + 1..];
        let mut escaped = false;
        let end = rest.char_indices().take_while(|(_, c)| !matches!(c, '\\' | '/' | '[')).find_map(|(i, c)| {
            let closes = c == ']' && i > 0 && !escaped;
            escaped = c == '`' && !escaped;
            closes.then_some(i)
        });
        let Some(end) = end else { continue };
        let class = &rest[..end];
        if class.starts_with(']') || class.contains(|c: char| is_ps_dash(c) || matches!(c, '\'' | '"' | '`' | '^')) {
            if class.contains(|c: char| c.is_ascii_alphabetic()) {
                out.push('a');
            }
            out.push(ANY_CHAR);
        } else {
            out.push_str(class);
        }
        out.push(']');
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    out
}

fn wildcard_letters(pattern: &str, name: &str) -> Option<usize> {
    let name: Vec<char> = name.chars().collect();
    let mut reach = vec![false; name.len() + 1];
    reach[0] = true;
    let mut letters = 0;
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        if c == '*' {
            for i in 1..reach.len() {
                reach[i] |= reach[i - 1];
            }
            continue;
        }
        let mut class = Vec::new();
        if c == '[' {
            loop {
                match chars.next()? {
                    ']' => break,
                    m => class.push(m),
                }
            }
        }
        let fits = |n: char| match c {
            '?' => true,
            '[' => class.contains(&n) || class.contains(&ANY_CHAR) || class.windows(3).any(|w| w[1] == '-' && w[0] <= n && n <= w[2]),
            _ => c == n,
        };
        letters += usize::from(c.is_ascii_alphabetic());
        for i in (1..reach.len()).rev() {
            reach[i] = reach[i - 1] && fits(name[i - 1]);
        }
        reach[0] = false;
        if !reach.contains(&true) {
            return None;
        }
    }
    reach[name.len()].then_some(letters)
}

fn names_registry_key(value: &str) -> bool {
    let v = normalize(&fold_unclear_classes(value)).trim().replace('/', "\\");
    let (provider, path) = match v.split_once("registry::") {
        Some((_, rest)) => (true, rest),
        None => (false, v.as_str()),
    };
    if !provider && !path.starts_with("hk") {
        return false;
    }
    let key = lexical_key(&path.replacen(':', ":\\", 1));
    let mut parts = key.split('\\').filter(|p| !p.is_empty());
    let Some(hive) = parts.next() else {
        return provider;
    };
    let short = !provider && !hive.ends_with(':') && !hive.starts_with("hkey_");
    let hive = hive.trim_end_matches(':');
    let mut parts: Vec<&str> = parts.collect();
    if short && parts.is_empty() {
        return false;
    }
    let is_hive = |names: [&str; 2]| names.iter().any(|n| *n == hive || (provider && wildcard_letters(hive, n).is_some()));
    let users = is_hive(["hku", "hkey_users"]);
    if users && !parts.is_empty() {
        parts.remove(0);
    }
    let over = |keys: &[&str]| {
        keys.iter().any(|k| k.split('\\').zip(&parts).all(|(name, part)| wildcard_letters(part, name).is_some()))
    };
    ((users || is_hive(["hkcu", "hkey_current_user"])) && over(HKCU_KEYS)) || (is_hive(["hklm", "hkey_local_machine"]) && over(HKLM_KEYS))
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

fn short_path(path: &str) -> String {
    let (drive, rest) = if path.as_bytes().get(1) == Some(&b':') { path.split_at(2) } else { ("", path) };
    let root = if rest.starts_with('\\') { "\\" } else { "" };
    let mut parts: Vec<&str> = Vec::new();
    for part in rest.split('\\') {
        if part == ".." {
            if parts.last().is_some_and(|p| *p != "..") {
                parts.pop();
            } else if root.is_empty() {
                parts.push(part);
            }
            continue;
        }
        let part = part.trim_end_matches(['.', ' ']);
        if !part.is_empty() {
            parts.push(part);
        }
    }
    format!("{drive}{root}{}", parts.join("\\"))
}

fn disk_lookup_ok(path: &str) -> bool {
    path.chars().count() <= MAX_LOOKUP_CHARS && path.split(['\\', '/']).count() <= MAX_LOOKUP_PARTS
}

fn names_home(value: &str, homes: &[String]) -> bool {
    let v = value.replace('/', "\\");
    let device = v.strip_prefix(r"\\?\").or_else(|| v.strip_prefix(r"\\.\"));
    let plain = device.unwrap_or(&v);
    let on_drive = plain.as_bytes().get(1) == Some(&b':');
    let share = v.starts_with(r"\\") && !on_drive;
    let mut keys = vec![lexical_key(plain)];
    // PRIVACY: a value from outside never makes the agent open a network path or a device: only plain local paths are looked up on disk.
    let short = short_path(plain);
    if disk_lookup_ok(&short) && !share && (on_drive || plain.contains('\\')) && !plain.contains(['?', '*']) && !super::engine::on_network_drive(plain) {
        keys.extend(path_forms(Path::new(&short)));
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
            "How to use netsh - Mozilla Firefox", "cmd - Google Search", "HKLM:\\Software key explained", "iex $(calc) `\"'; powershell",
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
            link.join("x").to_string_lossy().into_owned(), format!(r"{}{}\x", link.display(), r"\.".repeat(70)),
            format!(r"{}{}x", link.display(), "\\".repeat(70)), format!(r"{}{}\x", link.display(), r"\y\..".repeat(70)),
            format!(r"{}\{}link\x", base.display(), r".\".repeat(600)),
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
        for v in ["reg.exe", "REG.EXE", r"System32\reg", r"C:\Windows\System32\reg.exe", "C:/Windows/System32/reg", "reg.exe.", "r`eg.exe add", "reg add HKCU"] {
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
    fn scripts_that_start_another_program_keep_the_full_scan() {
        let _why = br_testwhy::why!("D-11 review G1/G2: 'python -c $args[0]', '.\\shim $args[0]' or 'icim Win32_Process' ran a filled-in value that the old scan blocked, because only names with .exe counted as running a value; interpreters, paths in command position and WMI keep the full scan");
        let home = Path::new(r"Q:\data\br");
        let scan = |script: &str| step(script, "{{ payload.text }}", "netsh", home);
        let missed: Vec<&str> = [
            "python -c $args[0]", "python3.11 -c $args[0]", "py -c $args[0]", "node -e $args[0]", "$args[0] | python -", "sc x.js $args[0]; node x.js",
            "npm help $args[0]", "npx $args[0]", "deno eval $args[0]", "bun -e $args[0]", "perl -e $args[0]", "ruby -e $args[0]", "php -r $args[0]",
            "bash -c $args[0]", "sh -c $args[0]", "git log --grep $args[0]", "gh issue create -t $args[0]", "ssh h $args[0]", "code $args[0]",
            "winget install $args[0]", "wt $args[0]", "conhost $args[0]", "forfiles /c $args[0]", "control $args[0]", "explorer $args[0]", "psexec $args[0]",
            "$r = python -c $args[0]", "$r=git log $args[0]", "if (1) { node -e $args[0] }", "if (1) {} node -e $args[0]", "return python -c $args[0]",
            "foreach ($l in python -c $args[0]) { $l }", "Get-Date\nnode -e $args[0]", "1 |\n  PYTHON -c $args[0]", "p`ython -c $args[0]", "pyth''on -c $args[0]",
            "param($a) python -c $a", "\"$(python -c $args[0])\"", "$args[0] | `\n python -",
            ".\\shim $args[0]", "./shim $args[0]", "yarn dlx $args[0]", "pnpm dlx $args[0]", "az $args[0]", "tsc $args[0]", "pip install $args[0]", "uv run $args[0]", "uvx $args[0]", "dotnet $args[0]",
            "java -jar $args[0]", "javaw -jar $args[0]", "docker run $args[0]", "lua -e $args[0]", "go run $args[0]", "cargo run $args[0]", "make $args[0]",
            "..\\shim $args[0]", "tools\\shim $args[0]", "C:\\t\\shim $args[0]", "~/shim $args[0]", "$r=.\\shim $args[0]",
            "([wmiclass]'Win32_Process').Create($args[0])", "icim -ClassName Win32_Process -MethodName Create -Arguments @{CommandLine=$args[0]}",
            "iwmi -Class $c -Name Create -ArgumentList $args[0]", "(gwmi -List $c).Create($args[0])", "gcim $c | icim -MethodName $m",
        ]
        .into_iter()
        .filter(|s| scan(s) != Some(REASON_DEVICE))
        .collect();
        assert!(missed.is_empty(), "not scanned: {missed:#?}");
        let blocked: Vec<&str> = [
            "Add-Content python.txt $args[0]", "Write-Output 'exit code' $args[0]", "$code = $args[0]", "$b = @{ code = $args[0]; git = 1 }",
            "Add-Content C:\\logs\\git.txt $args[0]", "Add-Content -Path .\\a.txt -Value $args[0]", "Add-Content \"$($env:TEMP)/logs/a.txt\" $args[0]",
            "Invoke-RestMethod \"https://h/$($args[0])/x\"", "Copy-Item `\n  C:\\a.txt C:\\b.txt", "$x = 5/2", "$x = 'C:\\a\\b.txt'", "# python and C:\\x\nGet-Date",
            "Write-Output 'Ask bash about git' $args[0]", "$python = 1; $x.control",
        ]
        .into_iter()
        .filter(|s| scan(s).is_some())
        .collect();
        assert!(blocked.is_empty(), "blocked for nothing: {blocked:#?}");
    }

    #[test]
    fn filled_in_registry_paths_over_betterrecall_keys_are_blocked() {
        let _why = br_testwhy::why!("D-11 review G3: Remove-Item $args[0] with 'HKCU:\\Software\\*' or the Run key reached BetterRecall's registry keys once values counted as plain text; a value that is a registry path to, above or over such a key is blocked");
        let home = Path::new(r"Q:\data\br");
        let hit = |v: &str| step("Remove-Item $args[0]", "{{ payload.text }}", v, home);
        let missed: Vec<&str> = [
            r"HKCU:", r"HKCU:\", r"HKCU:\Software", r"hkcu:/software/", r"HKCU:Software", r"HKCU:\Software\*", r"HKCU:\Software\B*", r"HKCU:\Software\[b-c]*",
            r"HKCU:\Software\*\UI", r"HKCU:\Software\x\..", r"HKCU:\Software\Microsoft", r"HKCU:\Software\Microsoft\Windows\CurrentVersion\Run",
            r"HKCU:\Software\Microsoft\Windows\CurrentVersion\R*", r"HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall", r"HKCU\Software",
            r"HKCU:\Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run", r"HKEY_CURRENT_USER", r"HKEY_CURRENT_USER\Software",
            r"Registry::HKEY_CURRENT_USER\Software", r"Registry::HKCU\Software\*", r"Registry::*", "Registry::", r"Microsoft.PowerShell.Core\Registry::HKEY_CURRENT_USER\Soft*",
            r"HKLM:\SOFTWARE", r"HKLM:\SOFTWARE\Celarvel", r"HKLM:\SOFTWARE\Celarvel\*", r"HKEY_USERS\S-1-5-21-1\Software", r"HKU:\*\Software\*", "HKEY_USERS",
            "HKCU:\\Software\\[X-c]etterRecall", "HKCU:\\Software\\[\"-c]etterRecall", "HKCU:\\Software\\['-c]etterRecall", "HKCU:\\Software\\[^-c]etterRecall", "HKCU:\\Software\\[`]b]etterRecall", "HKCU:\\Software\\[]b]etterRecall", "HKCU:\\Software\\[b`]]etterRecall", 
            r"-Path:HKCU:\Software", "\"HKCU:\\Software\"",
        ]
        .into_iter()
        .filter(|v| hit(v) != Some(REASON_REGISTRY))
        .collect();
        assert!(missed.is_empty(), "passed: {missed:#?}");
        for v in [r"HKCU:\Software\BetterRecall", r"HKCU:\Software\BetterRecal[l]\UI", r"Registry::HKEY_CURRENT_USER\Software\BetterRecall\UI"] {
            assert!(hit(v).is_some(), "{v}");
        }
        for v in [r"HKCU:\Software\Microsoft\Office", r"HKLM:\SYSTEM\CurrentControlSet", r"HKCU:\Console", "HKCU", "HKCU: what is it?", r"HKLM:\Software key explained", "*", r"*\Software"] {
            assert_eq!(hit(v), None, "{v}");
        }
    }

    #[test]
    fn plain_titles_with_reg_or_brackets_pass() {
        let _why = br_testwhy::why!("D-11 review G4: titles such as 'Login / Reg', 's/[a-z]*//g' or 'path/be*' were taken for reg.exe or a BetterRecall folder; bare reg counts only for scripts that run a value or for paths, and a wildcard needs four letters of the name or a path root");
        let home = Path::new(r"Q:\data\br");
        let hit = |v: &str| step("Add-Content log.txt $args[0]", "{{ payload.title }}", v, home);
        let blocked: Vec<&str> = [
            "reg", "Reg", "Reg.", "Reg ", "/reg", "Login / Reg", "s/[a-z]*//g", "https://x.com/[a-z]*/", "^/[A-Za-z0-9]*/x", "src/[slug]*", "news/*[Hot]*", "B*/C*",
            "path/be*", "A/B* test", "1/2 [ok] *", "C:\\x\\[a-c]etter", "C:\\x\\[0-9]*", "a/[c-z]etterRecall", "a/Better[x]ecall",
        ]
        .into_iter()
        .filter(|v| hit(v).is_some())
        .collect();
        assert!(blocked.is_empty(), "blocked for nothing: {blocked:#?}");
        assert_eq!(step("tool.exe $args[0]", "{{ payload.title }}", "Reg", home), Some(REASON_REGISTRY), "a script that runs a value");
        for v in [r"C:\x\B*\a", r"\\s\c$\[b]*\a", r"FileSystem::C:\x\be*", r"%LOCALAPPDATA%\B*", "x/Bett*", "x/*Recall", r"C:\x\[a-c]etterRecal[k-m]\a", r"C:\x\?etterRecall", r"C:\x\[a-c]*", "C:\\x\\Local\\[X-c]etterRecall", "C:\\x\\Local\\[\"-c]etterRecall", "C:\\x\\Local\\['-c]etterRecall", "C:\\x\\Local\\[^-c]etterRecall", "C:\\x\\Local\\[`]b]etterRecall", "C:\\x\\Local\\[]b]etterRecall", "C:\\x\\Local\\[b`]]etterRecall"] {
            assert_eq!(hit(v), Some(REASON_BETTERRECALL), "{v}");
        }
    }

    #[test]
    fn long_values_are_not_looked_up_on_disk() {
        let _why = br_testwhy::why!("D-11 review G5: a value of 'C:\\' and 16000 times 'a\\' held a shared action thread for 4 s, because every parent folder was looked up on disk; above 1024 characters or 64 parts only the text is checked");
        let base = std::env::var("BR_TEST_TMP").map(std::path::PathBuf::from).unwrap_or_else(|_| std::env::temp_dir());
        let base = base.join(format!("longval-{}", std::process::id()));
        let home = base.join("d");
        std::fs::create_dir_all(&home).unwrap();
        let t = std::time::Instant::now();
        assert_eq!(step("Remove-Item $args[0]", "{{ payload.text }}", &format!("C:\\{}", "a\\".repeat(16_000)), &home), None);
        assert!(t.elapsed() < std::time::Duration::from_secs(1), "{:?}", t.elapsed());
        assert!(!disk_lookup_ok(&"a\\".repeat(65)) && !disk_lookup_ok(&"a".repeat(1025)) && disk_lookup_ok(&home.to_string_lossy()));
        let long = format!(r"{}\{}x", home.display(), r".\".repeat(2_000));
        assert_eq!(step("Remove-Item $args[0]", "{{ payload.text }}", &long, &home), Some(REASON_BETTERRECALL), "the text check stays");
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
