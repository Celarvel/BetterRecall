// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! The agent exe must embed its Win32 resources (`build.rs`): `app.manifest`, the icon and version information.

fn exe_text() -> String {
    let bytes = std::fs::read(env!("CARGO_BIN_EXE_br-agent")).expect("agent exe");
    String::from_utf8_lossy(&bytes).into_owned()
}

#[test]
fn agent_exe_embeds_the_windows10_and_per_monitor_v2_manifest() {
    let _why = br_testwhy::why!("f2e6ebc: Rust agent captured nothing because DuplicateOutput1 requires Win10 supportedOS and PerMonitorV2 in the embedded manifest");
    let text = exe_text();
    assert!(
        text.contains("{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"),
        "supportedOS Windows 10 entry missing"
    );
    assert!(
        text.contains("PerMonitorV2"),
        "dpiAwareness PerMonitorV2 missing"
    );
    assert!(
        text.contains("Microsoft.Windows.Common-Controls"),
        "common controls v6 dependency missing"
    );
}

fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

#[test]
fn agent_exe_embeds_the_app_icon_and_version_info() {
    let _why = br_testwhy::why!("documented: agent exe must embed app.ico and VS_VERSION_INFO with OriginalFilename and ProductVersion (5f45baf, agents.md 2.5)");
    let exe = std::fs::read(env!("CARGO_BIN_EXE_br-agent")).expect("agent exe");
    assert!(
        contains(&exe, &utf16("VS_VERSION_INFO")),
        "version resource missing"
    );
    assert!(
        contains(&exe, &utf16("BetterRecall.Agent.exe")),
        "OriginalFilename missing"
    );
    assert!(
        contains(&exe, &utf16(env!("CARGO_PKG_VERSION"))),
        "ProductVersion missing"
    );
    let ico = include_bytes!("../../../../assets/icons/app.ico");
    let size = u32::from_le_bytes(ico[14..18].try_into().unwrap()) as usize;
    let offset = u32::from_le_bytes(ico[18..22].try_into().unwrap()) as usize;
    let image = &ico[offset..offset + size.min(256)];
    assert!(contains(&exe, image), "app.ico image missing");
}
