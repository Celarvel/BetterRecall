//! Manual check against real browser windows (ignored in normal runs): set BR_PROBE_HWNDS to a
//! comma list of window handles and run with `--ignored --nocapture`.

use br_agent::guardrails::browser_badge::BrowserBadgeDetector;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

#[test]
#[ignore]
fn probe_listed_windows() {
    let list = std::env::var("BR_PROBE_HWNDS").unwrap_or_default();
    // SAFETY: initializes COM as MTA on this manual test thread for UI Automation.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let mut d = BrowserBadgeDetector::new().expect("uia");
    for h in list.split(',').filter(|s| !s.is_empty()) {
        let hwnd: isize = h.trim().parse().expect("hwnd");
        let first = d.check(hwnd);
        let ms = d.last_check_ms();
        println!("hwnd {hwnd}: {first:?} in {ms:.1} ms");
    }
}
