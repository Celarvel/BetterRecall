// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Bundled Windows 10/11/Server build end-of-support table and 60-day update freshness rule.
//!
//! Update with each release.

use crate::model::DateYmd;
use crate::provider::OsVersionInfo;

/// Maximum days since the last installed Windows Update before `os-out-of-support` warns.
pub const MAX_DAYS_WITHOUT_UPDATE: i64 = 60;

/// Servicing channel inferred from Windows edition metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SupportChannel {
    Consumer,
    Enterprise,
    Ltsc,
    IoTLtsc,
    Server,
}

/// Support table row for a Windows build number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuildSupport {
    pub build: u32,
    pub label: &'static str,
    pub consumer_eos: Option<DateYmd>,
    pub enterprise_eos: Option<DateYmd>,
    pub ltsc_eos: Option<DateYmd>,
    pub iot_ltsc_eos: Option<DateYmd>,
    pub server_eos: Option<DateYmd>,
}

/// Bundled Windows 10, Windows 11, and Windows Server end-of-support dates.
///
/// Update with each release.
pub const SUPPORTED_BUILDS: &[BuildSupport] = &[
    // Windows 10
    BuildSupport {
        build: 10240,
        label: "Windows 10 1507",
        consumer_eos: Some(DateYmd::new(2017, 5, 9)),
        enterprise_eos: Some(DateYmd::new(2017, 5, 9)),
        ltsc_eos: Some(DateYmd::new(2025, 10, 14)),
        iot_ltsc_eos: Some(DateYmd::new(2025, 10, 14)),
        server_eos: None,
    },
    BuildSupport {
        build: 10586,
        label: "Windows 10 1511",
        consumer_eos: Some(DateYmd::new(2017, 10, 10)),
        enterprise_eos: Some(DateYmd::new(2017, 10, 10)),
        ltsc_eos: None,
        iot_ltsc_eos: None,
        server_eos: None,
    },
    BuildSupport {
        build: 14393,
        label: "Windows 10 1607 / Server 2016",
        consumer_eos: Some(DateYmd::new(2018, 4, 10)),
        enterprise_eos: Some(DateYmd::new(2019, 4, 9)),
        ltsc_eos: Some(DateYmd::new(2026, 10, 13)),
        iot_ltsc_eos: Some(DateYmd::new(2026, 10, 13)),
        server_eos: Some(DateYmd::new(2027, 1, 12)),
    },
    BuildSupport {
        build: 15063,
        label: "Windows 10 1703",
        consumer_eos: Some(DateYmd::new(2018, 10, 9)),
        enterprise_eos: Some(DateYmd::new(2019, 10, 8)),
        ltsc_eos: None,
        iot_ltsc_eos: None,
        server_eos: None,
    },
    BuildSupport {
        build: 16299,
        label: "Windows 10 1709",
        consumer_eos: Some(DateYmd::new(2019, 4, 9)),
        enterprise_eos: Some(DateYmd::new(2020, 10, 13)),
        ltsc_eos: None,
        iot_ltsc_eos: None,
        server_eos: None,
    },
    BuildSupport {
        build: 17134,
        label: "Windows 10 1803",
        consumer_eos: Some(DateYmd::new(2019, 11, 12)),
        enterprise_eos: Some(DateYmd::new(2021, 5, 11)),
        ltsc_eos: None,
        iot_ltsc_eos: None,
        server_eos: None,
    },
    BuildSupport {
        build: 17763,
        label: "Windows 10 1809 / Server 2019",
        consumer_eos: Some(DateYmd::new(2020, 11, 10)),
        enterprise_eos: Some(DateYmd::new(2021, 5, 11)),
        ltsc_eos: Some(DateYmd::new(2029, 1, 9)),
        iot_ltsc_eos: Some(DateYmd::new(2029, 1, 9)),
        server_eos: Some(DateYmd::new(2029, 1, 9)),
    },
    BuildSupport {
        build: 18362,
        label: "Windows 10 1903",
        consumer_eos: Some(DateYmd::new(2020, 12, 8)),
        enterprise_eos: Some(DateYmd::new(2020, 12, 8)),
        ltsc_eos: None,
        iot_ltsc_eos: None,
        server_eos: None,
    },
    BuildSupport {
        build: 18363,
        label: "Windows 10 1909",
        consumer_eos: Some(DateYmd::new(2021, 5, 11)),
        enterprise_eos: Some(DateYmd::new(2022, 5, 10)),
        ltsc_eos: None,
        iot_ltsc_eos: None,
        server_eos: None,
    },
    BuildSupport {
        build: 19041,
        label: "Windows 10 2004",
        consumer_eos: Some(DateYmd::new(2021, 12, 14)),
        enterprise_eos: Some(DateYmd::new(2021, 12, 14)),
        ltsc_eos: None,
        iot_ltsc_eos: None,
        server_eos: None,
    },
    BuildSupport {
        build: 19042,
        label: "Windows 10 20H2",
        consumer_eos: Some(DateYmd::new(2022, 5, 10)),
        enterprise_eos: Some(DateYmd::new(2023, 5, 9)),
        ltsc_eos: None,
        iot_ltsc_eos: None,
        server_eos: None,
    },
    BuildSupport {
        build: 19043,
        label: "Windows 10 21H1",
        consumer_eos: Some(DateYmd::new(2022, 12, 13)),
        enterprise_eos: Some(DateYmd::new(2022, 12, 13)),
        ltsc_eos: None,
        iot_ltsc_eos: None,
        server_eos: None,
    },
    BuildSupport {
        build: 19044,
        label: "Windows 10 21H2 / LTSC 2021",
        consumer_eos: Some(DateYmd::new(2023, 6, 13)),
        enterprise_eos: Some(DateYmd::new(2024, 6, 11)),
        ltsc_eos: Some(DateYmd::new(2027, 1, 12)),
        iot_ltsc_eos: Some(DateYmd::new(2032, 1, 13)),
        server_eos: None,
    },
    BuildSupport {
        build: 19045,
        label: "Windows 10 22H2",
        consumer_eos: Some(DateYmd::new(2025, 10, 14)),
        enterprise_eos: Some(DateYmd::new(2025, 10, 14)),
        ltsc_eos: None,
        iot_ltsc_eos: None,
        server_eos: None,
    },
    // Windows Server 2022
    BuildSupport {
        build: 20348,
        label: "Windows Server 2022",
        consumer_eos: None,
        enterprise_eos: None,
        ltsc_eos: None,
        iot_ltsc_eos: None,
        server_eos: Some(DateYmd::new(2031, 10, 14)),
    },
    // Windows 11
    BuildSupport {
        build: 22000,
        label: "Windows 11 21H2",
        consumer_eos: Some(DateYmd::new(2023, 10, 10)),
        enterprise_eos: Some(DateYmd::new(2024, 10, 8)),
        ltsc_eos: None,
        iot_ltsc_eos: None,
        server_eos: None,
    },
    BuildSupport {
        build: 22621,
        label: "Windows 11 22H2",
        consumer_eos: Some(DateYmd::new(2024, 10, 8)),
        enterprise_eos: Some(DateYmd::new(2025, 10, 14)),
        ltsc_eos: None,
        iot_ltsc_eos: None,
        server_eos: None,
    },
    BuildSupport {
        build: 22631,
        label: "Windows 11 23H2",
        consumer_eos: Some(DateYmd::new(2025, 11, 11)),
        enterprise_eos: Some(DateYmd::new(2026, 11, 10)),
        ltsc_eos: None,
        iot_ltsc_eos: None,
        server_eos: None,
    },
    BuildSupport {
        build: 26100,
        label: "Windows 11 24H2 / LTSC 2024 / Server 2025",
        consumer_eos: Some(DateYmd::new(2026, 10, 13)),
        enterprise_eos: Some(DateYmd::new(2027, 10, 12)),
        ltsc_eos: Some(DateYmd::new(2029, 10, 9)),
        iot_ltsc_eos: Some(DateYmd::new(2034, 10, 10)),
        server_eos: Some(DateYmd::new(2034, 10, 10)),
    },
    BuildSupport {
        build: 26200,
        label: "Windows 11 25H2",
        consumer_eos: Some(DateYmd::new(2027, 10, 12)),
        enterprise_eos: Some(DateYmd::new(2028, 10, 10)),
        ltsc_eos: None,
        iot_ltsc_eos: None,
        server_eos: None,
    },
];

/// Result of checking a Windows build against [`SUPPORTED_BUILDS`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SupportStatus {
    /// Build is within its servicing window as of `today`.
    Supported { end_of_support: DateYmd },
    /// Build passed its end-of-support date.
    OutOfSupport { end_of_support: DateYmd },
    /// Build predates Windows 10 (e.g. Windows 7 / 8.1) and is out of support.
    LegacyOutOfSupport,
    /// Build is newer than the newest row in the bundled table (e.g. Insider or future release).
    NewerThanTable,
}

/// Infers the servicing channel from `OsVersionInfo`.
pub fn classify_channel(info: &OsVersionInfo) -> SupportChannel {
    let ed = info.edition_id.to_ascii_lowercase();
    let prod = info.product_name.to_ascii_lowercase();

    if info.is_server || ed.contains("server") || prod.contains("server") {
        SupportChannel::Server
    } else if ed.contains("iotenterprises")
        || (prod.contains("iot") && (prod.contains("ltsc") || prod.contains("ltsb")))
    {
        SupportChannel::IoTLtsc
    } else if ed.contains("enterprises") || prod.contains("ltsc") || prod.contains("ltsb") {
        SupportChannel::Ltsc
    } else if ed.contains("enterprise") || ed.contains("education") {
        SupportChannel::Enterprise
    } else {
        SupportChannel::Consumer
    }
}

/// Looks up the end-of-support date for `info` and compares it against `today`.
pub fn check_build_support(info: &OsVersionInfo, today: DateYmd) -> SupportStatus {
    let min_build = SUPPORTED_BUILDS.first().map(|r| r.build).unwrap_or(10240);
    let max_build = SUPPORTED_BUILDS.last().map(|r| r.build).unwrap_or(26200);

    if info.build < min_build {
        return SupportStatus::LegacyOutOfSupport;
    }
    if info.build > max_build {
        return SupportStatus::NewerThanTable;
    }

    let channel = classify_channel(info);
    if let Some(row) = SUPPORTED_BUILDS.iter().find(|r| r.build == info.build) {
        let eos = match channel {
            SupportChannel::Server => row.server_eos.or(row.enterprise_eos).or(row.consumer_eos),
            SupportChannel::IoTLtsc => row
                .iot_ltsc_eos
                .or(row.ltsc_eos)
                .or(row.enterprise_eos)
                .or(row.consumer_eos),
            SupportChannel::Ltsc => row.ltsc_eos.or(row.enterprise_eos).or(row.consumer_eos),
            SupportChannel::Enterprise => row.enterprise_eos.or(row.consumer_eos),
            SupportChannel::Consumer => row.consumer_eos.or(row.enterprise_eos),
        };
        if let Some(end_of_support) = eos {
            return if today > end_of_support {
                SupportStatus::OutOfSupport { end_of_support }
            } else {
                SupportStatus::Supported { end_of_support }
            };
        }
    }

    // Unknown intermediate build (e.g. Insider preview between releases): do not false-positive.
    SupportStatus::NewerThanTable
}

/// Returns how many whole days elapsed since `last_update`, or `None` if within [`MAX_DAYS_WITHOUT_UPDATE`].
pub fn overdue_update_days(last_update: DateYmd, today: DateYmd) -> Option<i64> {
    let age = today.days_since_epoch() - last_update.days_since_epoch();
    (age > MAX_DAYS_WITHOUT_UPDATE).then_some(age)
}
