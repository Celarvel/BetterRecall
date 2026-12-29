// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Whisper model classes, mode caps and the bench pick (0.4.6 O2d).

use crate::model_pick::{self, ModelPick, PickCandidate, PickSource};
use crate::performance::WhisperRule;
use crate::WhisperBenchRow;

pub const LARGE: &str = "large-v3-turbo";
pub const SMALL: &str = "small";
pub const BASE: &str = "base";
pub const MODELS: [&str; 3] = [LARGE, SMALL, BASE];
pub const BENCH_CLIP_S: f64 = 10.0;
pub const SHIPPED_PRECISION: &str = "ov";
pub const MAX_WORD_ERROR: f64 = 0.35;

pub const VAD_COMPONENT: &str = "silero-vad";

pub fn component_id(model: &str) -> &'static str {
    match model.trim() {
        SMALL => "whisper-small",
        BASE => "whisper-base",
        _ => "whisper-large-v3-turbo",
    }
}

pub fn is_speech_component(id: &str) -> bool {
    id == VAD_COMPONENT || MODELS.iter().any(|m| component_id(m) == id)
}

pub fn audio_model(setting: &str, cap: WhisperRule, installed: &dyn Fn(&str) -> bool) -> &'static str {
    let s = setting.trim().to_ascii_lowercase();
    if let Some(m) = MODELS.iter().copied().find(|m| *m == s) {
        return m;
    }
    MODELS
        .iter()
        .copied()
        .find(|m| cap_allows(cap, m) && installed(component_id(m)))
        .unwrap_or_else(|| largest_allowed(cap))
}

pub fn class_rank(model: &str) -> i32 {
    match model {
        LARGE => 3,
        SMALL => 2,
        BASE => 1,
        _ => 0,
    }
}

pub fn download_mb(model: &str) -> i64 {
    match model {
        SMALL => 250,
        BASE => 80,
        _ => 1600,
    }
}

pub fn cap_rank(cap: WhisperRule) -> i32 {
    match cap {
        WhisperRule::Base => class_rank(BASE),
        WhisperRule::Small => class_rank(SMALL),
        WhisperRule::Uncapped => class_rank(LARGE),
    }
}

pub fn cap_allows(cap: WhisperRule, model: &str) -> bool {
    class_rank(model) <= cap_rank(cap)
}

pub fn pick_candidate(r: &WhisperBenchRow, cap: WhisperRule) -> PickCandidate {
    PickCandidate {
        class: r.model.clone(),
        precision: Some(SHIPPED_PRECISION.to_string()),
        device: r.device.clone(),
        class_rank: class_rank(&r.model),
        cost: r.rtf,
        mem_mb: r.mem_mb,
        ok: r.ok,
        headroom_ok: true,
        capped: !cap_allows(cap, &r.model),
    }
}

pub fn bench_pick(rows: &[WhisperBenchRow], cap: WhisperRule) -> Option<usize> {
    bench_pick_in(rows, cap, f64::INFINITY)
}

pub fn bench_pick_in(rows: &[WhisperBenchRow], cap: WhisperRule, budget_mb: f64) -> Option<usize> {
    let cands: Vec<_> = rows.iter().map(|r| pick_candidate(r, cap)).collect();
    model_pick::pick_in_budget(&cands, model_pick::WHISPER_RTF, budget_mb)
}

pub fn mark_pick(rows: &mut [WhisperBenchRow], cap: WhisperRule) -> Option<usize> {
    mark_pick_in(rows, cap, f64::INFINITY)
}

pub fn mark_pick_in(rows: &mut [WhisperBenchRow], cap: WhisperRule, budget_mb: f64) -> Option<usize> {
    let picked = bench_pick_in(rows, cap, budget_mb);
    for (i, r) in rows.iter_mut().enumerate() {
        r.picked = Some(i) == picked;
        r.meets_target = r.ok && model_pick::meets_target(r.rtf, model_pick::WHISPER_RTF);
    }
    picked
}

pub fn keeps_up(rows: &[WhisperBenchRow], i: usize) -> bool {
    rows.get(i)
        .is_some_and(|r| r.ok && model_pick::meets_target(r.rtf, model_pick::WHISPER_RTF))
}

pub fn cannot_keep_up(rows: &[WhisperBenchRow]) -> bool {
    let mut ok = rows.iter().filter(|r| r.ok).peekable();
    ok.peek().is_some() && ok.all(|r| r.rtf > 1.0)
}

pub fn smaller(model: &str) -> Option<&'static str> {
    match model {
        LARGE => Some(SMALL),
        SMALL => Some(BASE),
        _ => None,
    }
}

pub fn largest_allowed(cap: WhisperRule) -> &'static str {
    match cap {
        WhisperRule::Base => BASE,
        WhisperRule::Small => SMALL,
        WhisperRule::Uncapped => LARGE,
    }
}

pub fn download_offer(
    rows: &[WhisperBenchRow],
    cap: WhisperRule,
) -> Option<(&'static str, Option<&WhisperBenchRow>)> {
    if rows.is_empty() {
        return Some((if cap == WhisperRule::Base { BASE } else { SMALL }, None));
    }
    let picked = bench_pick(rows, cap).map(|i| &rows[i])?;
    if picked.ok && model_pick::meets_target(picked.rtf, model_pick::WHISPER_RTF) {
        return None;
    }
    let mut next = smaller(&picked.model);
    while let Some(m) = next {
        if !rows.iter().any(|r| r.model == m) {
            return cap_allows(cap, m).then_some((m, Some(picked)));
        }
        next = smaller(m);
    }
    None
}

pub fn apply_pick(
    setting: &str,
    cap: WhisperRule,
    pick: Option<&ModelPick>,
) -> (Option<String>, Option<String>, PickSource) {
    let s = setting.trim().to_ascii_lowercase();
    if MODELS.contains(&s.as_str()) {
        return (Some(s), None, PickSource::User);
    }
    match pick {
        Some(p) if cap_allows(cap, &p.class) => {
            (Some(p.class.clone()), Some(p.device.clone()), PickSource::Auto)
        }
        Some(_) => (Some(largest_allowed(cap).to_string()), None, PickSource::Cap),
        None if cap != WhisperRule::Uncapped => {
            (Some(largest_allowed(cap).to_string()), None, PickSource::Cap)
        }
        None => (None, None, PickSource::Auto),
    }
}

pub fn wanted_size(setting: &str, cap: WhisperRule) -> (Option<&'static str>, PickSource) {
    let s = setting.trim().to_ascii_lowercase();
    if let Some(m) = MODELS.into_iter().find(|m| *m == s) {
        return (Some(m), PickSource::User);
    }
    if cap == WhisperRule::Uncapped {
        (None, PickSource::Auto)
    } else {
        (Some(largest_allowed(cap)), PickSource::Cap)
    }
}

pub fn normalized_words(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_alphanumeric() { c.to_ascii_lowercase() } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn transcript_error(expected: &str, got: &str) -> f64 {
    model_pick::char_error_rate(&normalized_words(expected), &normalized_words(got))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(model: &str, device: &str, rtf: f64) -> WhisperBenchRow {
        WhisperBenchRow {
            model: model.to_string(),
            device: device.to_string(),
            rtf,
            ok: true,
            ..Default::default()
        }
    }

    #[test]
    fn pick_prefers_largest_within_target_and_respects_the_cap() {
        let _why = br_testwhy::why!("documented: Whisper model pick chooses largest model meeting RTF 0.5 target within mode whisperCap (agents.md 3.5, 3.10)");
        let mut rows = vec![
            row(LARGE, "GPU.0", 0.4),
            row(SMALL, "CPU", 0.2),
            row(BASE, "CPU", 0.05),
        ];
        assert_eq!(Some(0), mark_pick(&mut rows, WhisperRule::Uncapped));
        assert!(rows[0].picked && rows[0].meets_target);
        assert_eq!(Some(1), mark_pick(&mut rows, WhisperRule::Small));
        assert_eq!(Some(2), mark_pick(&mut rows, WhisperRule::Base));
    }

    #[test]
    fn keeps_up_only_within_the_real_time_target() {
        let _why = br_testwhy::why!("005be97: balanced auto Whisper pick kept slow CPU models; keeps_up must require ok and positive RTF within WHISPER_RTF");
        let rows = vec![row(LARGE, "CPU", 7.5), row(SMALL, "CPU", 0.45), row(BASE, "CPU", 0.0)];
        assert!(!keeps_up(&rows, 0));
        assert!(keeps_up(&rows, 1));
        assert!(!keeps_up(&rows, 2));
        assert!(!keeps_up(&rows, 9));
        let mut failed = row(SMALL, "CPU", 0.2);
        failed.ok = false;
        assert!(!keeps_up(&[failed], 0));
    }

    #[test]
    fn none_within_target_takes_the_fastest_and_flags_cannot_keep_up() {
        let _why = br_testwhy::why!("documented: when no Whisper model meets RTF target, fastest runnable is selected and RTF > 1.0 flags cannot_keep_up (agents.md 3.5)");
        let rows = vec![row(LARGE, "CPU", 7.5), row(SMALL, "CPU", 1.6)];
        assert_eq!(Some(1), bench_pick(&rows, WhisperRule::Uncapped));
        assert!(cannot_keep_up(&rows));
        assert!(!cannot_keep_up(&[row(SMALL, "CPU", 0.9)]));
        assert!(!cannot_keep_up(&[]));
    }

    #[test]
    fn download_offer_names_the_next_smaller_missing_model() {
        let _why = br_testwhy::why!("documented: recommender offers next smaller missing Whisper model within whisper_rule when installed models miss target (agents.md 3.4)");
        let rows = vec![row(LARGE, "CPU", 7.5)];
        let mut marked = rows.clone();
        mark_pick(&mut marked, WhisperRule::Uncapped);
        assert_eq!(Some(SMALL), download_offer(&marked, WhisperRule::Uncapped).map(|o| o.0));
        let mut both = vec![row(LARGE, "CPU", 7.5), row(SMALL, "CPU", 1.6)];
        mark_pick(&mut both, WhisperRule::Uncapped);
        assert_eq!(Some(BASE), download_offer(&both, WhisperRule::Uncapped).map(|o| o.0));
        let mut fast = vec![row(SMALL, "CPU", 0.3)];
        mark_pick(&mut fast, WhisperRule::Uncapped);
        assert_eq!(None, download_offer(&fast, WhisperRule::Uncapped));
        assert_eq!(Some(SMALL), download_offer(&[], WhisperRule::Uncapped).map(|o| o.0));
        assert_eq!(Some(BASE), download_offer(&[], WhisperRule::Base).map(|o| o.0));
    }

    #[test]
    fn apply_pick_user_value_wins_and_cap_limits_auto() {
        let _why = br_testwhy::why!("documented: explicit audio.whisperModel wins while auto follows bench pick capped by mode whisperCap (agents.md 3.10)");
        let p = ModelPick::of(
            model_pick::KIND_WHISPER,
            &pick_candidate(&row(LARGE, "GPU.0", 0.3), WhisperRule::Uncapped),
            model_pick::WHISPER_RTF,
            Default::default(),
            String::new(),
        );
        assert_eq!(
            (Some(BASE.to_string()), None, PickSource::User),
            apply_pick("base", WhisperRule::Uncapped, Some(&p))
        );
        assert_eq!(
            (Some(LARGE.to_string()), Some("GPU.0".to_string()), PickSource::Auto),
            apply_pick("auto", WhisperRule::Uncapped, Some(&p))
        );
        assert_eq!(
            (Some(SMALL.to_string()), None, PickSource::Cap),
            apply_pick("auto", WhisperRule::Small, Some(&p))
        );
        assert_eq!((None, None, PickSource::Auto), apply_pick("auto", WhisperRule::Uncapped, None));
        assert_eq!(
            (Some(BASE.to_string()), None, PickSource::Cap),
            apply_pick("auto", WhisperRule::Base, None)
        );
    }
}
