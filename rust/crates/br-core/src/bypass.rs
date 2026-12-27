// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Bypass permissions in the running agent: which features run without asking now, when that ends, and when to suggest it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use br_contracts::bypass::{BypassActive, BypassFeature, BypassTerm, BypassTerms, ProgramAsk, ProgramBypass};
use chrono::{DateTime, Utc};

use crate::bypass_ends::{self, Ends, Saved};
use crate::log::Log;
use crate::program_bypass::{AskKind, BlockedNow, ProgramId, Programs};
use crate::settings_store::SettingsStore;
use crate::store::EncryptedStore;
use crate::win32;

pub const BYPASS_SEEN_META: &str = "bypass_seen";
const SEEN_EVERY_MS: i64 = 60_000;

type WallClock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;
type TickClock = Arc<dyn Fn() -> i64 + Send + Sync>;

// PRIVACY: proof that this process checked Windows Hello or the password just now; only this crate can make one.
pub struct BypassToken(());

impl BypassToken {
    pub(crate) fn identity_checked() -> Self {
        Self(())
    }
}

struct Live {
    term: BypassTerm,
    deadline: Option<i64>,
}

#[derive(Default)]
struct State {
    loaded: bool,
    live: BTreeMap<BypassFeature, Live>,
    timed_out: Vec<BypassFeature>,
    epoch: u64,
    seen_at: Option<i64>,
    unsaved_ends: Ends,
    ends_wait_in_file: bool,
    programs: Programs,
}

impl State {
    fn note_end(&mut self, f: BypassFeature, at: i64) {
        bypass_ends::add(&mut self.unsaved_ends, f.id(), at);
        self.ends_wait_in_file = false;
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct BypassTick {
    pub timed_out: Vec<BypassFeature>,
    pub asks: Vec<ProgramAsk>,
    pub programs_ended: Vec<String>,
}

pub struct Bypass {
    st: Mutex<State>,
    clocks: Mutex<(WallClock, TickClock)>,
    home: OnceLock<PathBuf>,
}

impl Default for Bypass {
    fn default() -> Self {
        Self {
            st: Mutex::new(State::default()),
            clocks: Mutex::new((Arc::new(Utc::now), Arc::new(win32::tick_count64))),
            home: OnceLock::new(),
        }
    }
}

impl Bypass {
    pub(crate) fn at(home: &Path) -> Self {
        let b = Self::default();
        let _ = b.home.set(home.to_path_buf());
        b
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn time(&self) -> (DateTime<Utc>, i64) {
        let (wall, ticks) = self.clocks.lock().unwrap_or_else(|e| e.into_inner()).clone();
        (wall(), ticks())
    }

    #[doc(hidden)]
    pub fn set_clocks_for_test(
        &self,
        wall: impl Fn() -> DateTime<Utc> + Send + Sync + 'static,
        ticks: impl Fn() -> i64 + Send + Sync + 'static,
    ) {
        *self.clocks.lock().unwrap_or_else(|e| e.into_inner()) = (Arc::new(wall), Arc::new(ticks));
    }

    pub fn ticks(&self) -> i64 {
        self.time().1
    }

    // PRIVACY: the wall clock and the uptime, which counts sleep, both have to say that there is time left. What ended once stays ended.
    fn end_overdue(&self, st: &mut State) {
        let (now, ticks) = self.time();
        let over: Vec<BypassFeature> = st
            .live
            .iter()
            .filter(|(_, l)| !l.term.active_at(now) || l.deadline.is_some_and(|d| ticks >= d))
            .map(|(f, _)| *f)
            .collect();
        for f in over {
            if let Some(l) = st.live.remove(&f) {
                st.note_end(f, now.max(l.term.from).timestamp_millis());
            }
            st.timed_out.push(f);
        }
        st.programs.end_overdue(now, ticks);
    }

    pub fn on(&self, feature: BypassFeature) -> bool {
        let mut st = self.lock();
        self.end_overdue(&mut st);
        st.live.contains_key(&feature)
    }

    pub fn active(&self) -> Vec<BypassActive> {
        let mut st = self.lock();
        self.end_overdue(&mut st);
        st.live
            .iter()
            .map(|(f, l)| BypassActive {
                feature: f.id().to_string(),
                from: l.term.from,
                until: l.term.until,
            })
            .collect()
    }

    pub fn loaded(&self) -> bool {
        self.lock().loaded
    }

    pub(crate) fn epoch(&self) -> u64 {
        self.lock().epoch
    }

    fn live(&self, term: BypassTerm) -> Option<Live> {
        let (now, ticks) = self.time();
        term.active_at(now).then(|| Live {
            term,
            deadline: term.until.map(|u| ticks.saturating_add((u - now).num_milliseconds())),
        })
    }

    // PRIVACY: only for terms whose signature was checked; the stored value itself never turns anything on.
    pub(crate) fn load(&self, terms: &BypassTerms) {
        let live: Vec<_> = terms.iter().map(|(f, t)| (f, self.live(t))).collect();
        let mut st = self.lock();
        if std::mem::replace(&mut st.loaded, true) {
            return;
        }
        for (f, l) in live {
            match l {
                Some(l) => {
                    st.live.insert(f, l);
                }
                None => st.timed_out.push(f),
            }
        }
    }

    pub(crate) fn starting(&self, minutes: i64) -> Option<BypassTerm> {
        BypassTerm::starting(self.time().0, minutes)
    }

    pub(crate) fn activate(
        &self,
        features: &[BypassFeature],
        term: BypassTerm,
        epoch: u64,
        _checked: &BypassToken,
    ) -> bool {
        let live: Vec<_> = features.iter().filter_map(|f| Some((*f, self.live(term)?))).collect();
        let mut st = self.lock();
        if st.epoch != epoch || live.len() != features.len() {
            return false;
        }
        st.loaded = true;
        st.timed_out.retain(|f| !features.contains(f));
        st.live.extend(live);
        true
    }

    pub fn end(&self, features: &[BypassFeature]) {
        self.end_stored(features, &BypassTerms::default());
    }

    // PRIVACY: an end is noted at the start of the term or later, so it also wins when the clock was set back.
    pub(crate) fn end_stored(&self, features: &[BypassFeature], stored: &BypassTerms) {
        let now = self.time().0;
        let mut st = self.lock();
        st.epoch += 1;
        for f in features {
            let live = st.live.get(f).map(|l| l.term.from);
            let from = live.max(stored.get(*f).map(|t| t.from));
            st.note_end(*f, from.map_or(now, |t| t.max(now)).timestamp_millis());
        }
        st.live.retain(|f, _| !features.contains(f));
        st.timed_out.retain(|f| !features.contains(f));
    }

    // PRIVACY: a panic or a wiped history also settles what was stored and not checked yet.
    pub fn end_all(&self) {
        self.end(&BypassFeature::ALL);
        let now = self.time().0.timestamp_millis();
        let mut st = self.lock();
        bypass_ends::add(&mut st.unsaved_ends, bypass_ends::CHATS, now);
        st.ends_wait_in_file = false;
        st.loaded = true;
        st.programs.end_all();
    }

    // PRIVACY: None means that an end may be missing, so no chat may go on without asking.
    fn chats_ended(&self, db: &EncryptedStore) -> Option<i64> {
        let kept = bypass_ends::read(self.home.get().map_or(Path::new(""), PathBuf::as_path), db)?;
        let ended = |e: &Ends| e.get(bypass_ends::CHATS).copied().unwrap_or(i64::MIN);
        Some(ended(&kept).max(ended(&self.unsaved_ends())))
    }

    pub(crate) fn chat_on(&self, db: &EncryptedStore, since: i64) -> bool {
        self.chats_ended(db).is_some_and(|end| since > end)
    }

    // PRIVACY: later than the last end, also when the clock was set back, so only a checked turn-on counts again.
    pub(crate) fn chat_start(&self, db: &EncryptedStore, _checked: &BypassToken) -> Option<i64> {
        let end = self.chats_ended(db)?;
        Some(self.time().0.timestamp_millis().max(end.saturating_add(1)))
    }

    pub(crate) fn unsaved_ends(&self) -> Ends {
        self.lock().unsaved_ends.clone()
    }

    pub(crate) fn ends_only_in_memory(&self) -> bool {
        let st = self.lock();
        !st.unsaved_ends.is_empty() && !st.ends_wait_in_file
    }

    // LOCK: the state lock is not held while the history or the file is written.
    pub(crate) fn save_ends(&self, home: &Path, db: Option<&EncryptedStore>) -> Saved {
        let ends = {
            let st = self.lock();
            if st.unsaved_ends.is_empty() {
                return Saved::History;
            }
            if db.is_none() && st.ends_wait_in_file {
                return Saved::File;
            }
            st.unsaved_ends.clone()
        };
        let saved = bypass_ends::save(home, db, &ends);
        let mut st = self.lock();
        if st.unsaved_ends == ends {
            st.ends_wait_in_file = saved == Saved::File;
            if saved == Saved::History {
                st.unsaved_ends.clear();
            }
        }
        saved
    }

    // LOCK: holds the state lock over the write, so an end that comes now is noted after it and stays.
    pub(crate) fn forget_ends(&self, home: &Path, db: &EncryptedStore, features: &[BypassFeature], epoch: u64) -> bool {
        let mut st = self.lock();
        if st.epoch != epoch || features.iter().any(|f| !st.live.contains_key(f)) {
            return false;
        }
        if !bypass_ends::forget(home, db, features) {
            return false;
        }
        st.unsaved_ends.retain(|f, _| !features.iter().any(|x| x.id() == f));
        true
    }

    fn with_programs<R>(&self, f: impl FnOnce(&mut Programs, DateTime<Utc>, i64) -> R) -> R {
        let (now, ticks) = self.time();
        let mut st = self.lock();
        self.end_overdue(&mut st);
        f(&mut st.programs, now, ticks)
    }

    // PRIVACY: the switch of a feature, or the bypass of this one program for this kind of request.
    pub fn covers(&self, who: Option<&ProgramId>, kind: &AskKind) -> Option<&'static str> {
        if self.on(kind.feature()) {
            return Some(kind.feature().id());
        }
        let who = who?;
        self.with_programs(|p, _, _| p.on(&who.id, kind)).then_some("program")
    }

    pub fn note_approved(&self, who: Option<&ProgramId>, name: &str, kind: AskKind) {
        if let Some(who) = who
            && self.covers(Some(who), &kind).is_none()
        {
            self.with_programs(|p, _, ticks| p.note_approved(who, name, kind, ticks));
        }
    }

    pub fn programs(&self) -> Vec<ProgramBypass> {
        self.with_programs(|p, _, _| p.rows())
    }

    pub(crate) fn program_ask(&self, id: &str) -> Option<(ProgramAsk, ProgramId)> {
        self.with_programs(|p, _, _| p.ask(id))
    }

    pub(crate) fn allow_program(&self, ask: &str, epoch: u64, _checked: &BypassToken) -> bool {
        let (now, ticks) = self.time();
        let mut st = self.lock();
        self.end_overdue(&mut st);
        st.epoch == epoch && st.programs.allow(ask, now, ticks)
    }

    pub(crate) fn end_program_row(&self, id: &str) -> bool {
        self.with_programs(|p, _, _| p.end(id))
    }

    pub fn end_program(&self, who: &ProgramId) {
        self.with_programs(|p, _, _| p.end_program(&who.id));
    }

    pub(crate) fn end_way_in(&self, mcp: bool) {
        self.with_programs(|p, _, _| p.end_way_in(mcp));
    }

    pub(crate) fn block_now(&self, who: &ProgramId, name: &str) {
        self.with_programs(|p, _, _| p.block(&who.id, name));
    }

    pub fn is_blocked_now(&self, who: Option<&ProgramId>) -> bool {
        who.is_some_and(|w| self.with_programs(|p, _, _| p.is_blocked(&w.id)))
    }

    pub(crate) fn blocked_now(&self) -> Vec<BlockedNow> {
        self.with_programs(|p, _, _| p.blocked())
    }

    pub(crate) fn unblock_now(&self, id: &str) -> bool {
        self.with_programs(|p, _, _| p.unblock(id))
    }

    // PRIVACY: the last time seen is kept in the encrypted history, so a clock set back before a restart is noticed.
    fn keep_seen(&self, db: Option<&EncryptedStore>) {
        let (now, ticks) = self.time();
        {
            let mut st = self.lock();
            if st.live.is_empty() || st.seen_at.is_some_and(|t| ticks.saturating_sub(t) < SEEN_EVERY_MS) {
                return;
            }
            st.seen_at = Some(ticks);
        }
        if let Some(db) = db
            && let Err(e) = db.set_meta(BYPASS_SEEN_META, Some(&now.timestamp_millis().to_string()))
        {
            Log::warn_err("bypass: last time not saved", &e.to_string());
        }
    }

    pub(crate) fn clock_went_back(&self, db: &EncryptedStore) -> bool {
        match db.get_meta(BYPASS_SEEN_META) {
            Ok(None) => false,
            Ok(Some(seen)) => {
                let now = self.time().0.timestamp_millis();
                seen.parse::<i64>().map_or(true, |s| now < s)
            }
            Err(_) => true,
        }
    }

    pub(crate) fn forget_seen_time(&self) {
        self.lock().seen_at = None;
    }

    // LOCK: takes the settings write lock when something has to be saved; call it from no settings listener.
    pub fn tick(settings: &SettingsStore, db: Option<&EncryptedStore>) -> BypassTick {
        let b = settings.bypass();
        let out = {
            let mut st = b.lock();
            b.end_overdue(&mut st);
            BypassTick {
                timed_out: std::mem::take(&mut st.timed_out),
                asks: st.programs.take_new_asks(),
                programs_ended: st.programs.take_ended(),
            }
        };
        settings.save_ended_bypass(db);
        b.keep_seen(db);
        out
    }
}
