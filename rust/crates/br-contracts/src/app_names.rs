// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Names people know for programs that Windows reports by file name, such as "Microsoft Teams" for ms-teams.

const NAMES: &[(&str, &str)] = &[
    ("7zfm", "7-Zip"),
    ("acrobat", "Adobe Acrobat"),
    ("acrord32", "Adobe Acrobat Reader"),
    ("adobe premiere pro", "Adobe Premiere Pro"),
    ("afterfx", "Adobe After Effects"),
    ("betterrecall.ui", "BetterRecall"),
    ("blender", "Blender"),
    ("brave", "Brave"),
    ("calculatorapp", "Calculator"),
    ("chatgpt", "ChatGPT"),
    ("chrome", "Google Chrome"),
    ("claude", "Claude"),
    ("cmd", "Command Prompt"),
    ("code", "Visual Studio Code"),
    ("cursor", "Cursor"),
    ("devenv", "Visual Studio"),
    ("discord", "Discord"),
    ("excel", "Microsoft Excel"),
    ("explorer", "File Explorer"),
    ("figma", "Figma"),
    ("firefox", "Firefox"),
    ("idea64", "IntelliJ IDEA"),
    ("illustrator", "Adobe Illustrator"),
    ("mpc-hc64", "MPC-HC"),
    ("ms-teams", "Microsoft Teams"),
    ("msaccess", "Microsoft Access"),
    ("msedge", "Microsoft Edge"),
    ("mspaint", "Paint"),
    ("mspub", "Microsoft Publisher"),
    ("mstsc", "Remote Desktop"),
    ("notepad", "Notepad"),
    ("notion", "Notion"),
    ("obs64", "OBS Studio"),
    ("obsidian", "Obsidian"),
    ("olk", "Outlook (new)"),
    ("onenote", "Microsoft OneNote"),
    ("opera", "Opera"),
    ("outlook", "Microsoft Outlook"),
    ("phoneexperiencehost", "Phone Link"),
    ("photos", "Photos"),
    ("photoshop", "Adobe Photoshop"),
    ("powerpnt", "Microsoft PowerPoint"),
    ("powershell", "Windows PowerShell"),
    ("pwsh", "PowerShell"),
    ("pycharm64", "PyCharm"),
    ("regedit", "Registry Editor"),
    ("searchhost", "Windows Search"),
    ("signal", "Signal"),
    ("slack", "Slack"),
    ("snippingtool", "Snipping Tool"),
    ("soffice.bin", "LibreOffice"),
    ("spotify", "Spotify"),
    ("steamwebhelper", "Steam"),
    ("studio64", "Android Studio"),
    ("systemsettings", "Windows Settings"),
    ("taskmgr", "Task Manager"),
    ("teams", "Microsoft Teams (classic)"),
    ("telegram", "Telegram"),
    ("thunderbird", "Thunderbird"),
    ("vivaldi", "Vivaldi"),
    ("vlc", "VLC media player"),
    ("webstorm64", "WebStorm"),
    ("whatsapp.root", "WhatsApp"),
    ("windowsterminal", "Windows Terminal"),
    ("winrar", "WinRAR"),
    ("winstore.app", "Microsoft Store"),
    ("winword", "Microsoft Word"),
    ("zalo", "Zalo"),
    ("zoom", "Zoom"),
];

pub fn stem(app: &str) -> &str {
    let app = app.trim();
    let n = app.len();
    if n >= 4 && app.as_bytes()[n - 4..].eq_ignore_ascii_case(b".exe") {
        &app[..n - 4]
    } else {
        app
    }
}

pub fn label(app: &str) -> &str {
    let stem = stem(app);
    NAMES
        .iter()
        .find(|(program, _)| program.eq_ignore_ascii_case(stem))
        .map_or(stem, |(_, name)| name)
}

pub fn program_named(name: &str) -> Option<&'static str> {
    let name = name.trim();
    NAMES
        .iter()
        .find(|(_, known)| known.to_lowercase() == name.to_lowercase())
        .map(|(program, _)| *program)
}

pub fn label_with_program(app: &str) -> String {
    let (name, stem) = (label(app), stem(app));
    if name.eq_ignore_ascii_case(stem) {
        app.to_string()
    } else {
        format!("{name} ({app})")
    }
}
