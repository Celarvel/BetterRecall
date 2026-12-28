// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Text index: words inside unspaced scripts, the one-time index rebuild, replay rows and the re-read offer.

mod common;

use std::time::Duration;

use br_contracts::{DataPaths, NewReplayFrame, SearchMode};
use br_core::{Connection, EncryptedStore};
use chrono::{Duration as ChronoDuration, Utc};

use common::{FAKE_WEBP, TempStore, audio, find, hex_upper, screen};

fn raw_conn(t: &TempStore) -> Connection {
    let c = Connection::open(&DataPaths::store_db(t.home.path())).expect("open");
    c.exec_batch("PRAGMA cipher='sqlcipher'").expect("cipher");
    c.exec_batch("PRAGMA legacy=4").expect("legacy");
    c.exec_batch(&format!("PRAGMA key=\"x'{}'\"", hex_upper(&t.key))).expect("key");
    c
}

fn add_text(s: &EncryptedStore, n: i64, title: &str, text: &str) -> String {
    let mut c = screen(Utc::now() - ChronoDuration::minutes(n), "notes.exe", title, true);
    c.text = Some(text.to_string());
    let id = s.add_screen_capture(&c).expect("add");
    s.settle_without_vector(&id).expect("settle");
    id
}

fn hits(s: &EncryptedStore, q: &str) -> Vec<String> {
    find(s, q, &[], SearchMode::Text, 50, 1 << 20).results.into_iter().map(|h| h.id).collect()
}

const OLD_STORE: &str = "DROP TRIGGER captures_fts_added;
    DROP TRIGGER captures_fts_changed;
    DROP TABLE fts_queue;
    DELETE FROM meta WHERE k='fts_split';
    DELETE FROM fts;
    INSERT INTO fts(rowid, title, app, text) SELECT rid, title, app, text FROM captures WHERE state = 1;";

#[test]
fn words_inside_unspaced_text_are_found_b9() {
    let _why = br_testwhy::why!("0.7.1 B9: a run of Chinese, Japanese or Thai text was one search word, so a word inside it was never found, and words with \u{111} were not found when typed without accents; each such letter is indexed alone and a query run is a phrase");
    let t = TempStore::new();
    let s = t.store();
    let zh = add_text(s, 1, "Chat", "\u{660e}\u{5929}\u{7684}\u{4f1a}\u{8bae}\u{6539}\u{5230}\u{4e0b}\u{5348}");
    let ja = add_text(s, 2, "Mail", "\u{65b0}\u{3057}\u{3044}\u{30d7}\u{30ed}\u{30b8}\u{30a7}\u{30af}\u{30c8}\u{306e}\u{8cc7}\u{6599}");
    let th = add_text(s, 3, "Web", "\u{e2a}\u{e27}\u{e31}\u{e2a}\u{e14}\u{e35}\u{e1b}\u{e23}\u{e30}\u{e40}\u{e17}\u{e28}\u{e44}\u{e17}\u{e22}");
    let vi = add_text(s, 4, "Map", "\u{110}\u{1b0}\u{1edd}ng L\u{ea} L\u{1ee3}i");
    let mixed = add_text(s, 5, "Doc", "\u{4f7f}\u{7528}Windows11\u{7cfb}\u{7edf}");
    assert_eq!(vec![zh.clone()], hits(s, "\u{4f1a}\u{8bae}"));
    assert!(hits(s, "\u{8bae}\u{4f1a}").is_empty(), "letters must be in the typed order");
    assert_eq!(vec![ja], hits(s, "\u{30d7}\u{30ed}\u{30b8}\u{30a7}\u{30af}\u{30c8}"));
    assert_eq!(vec![th], hits(s, "\u{e1b}\u{e23}\u{e30}\u{e40}\u{e17}\u{e28}"));
    for q in ["duong", "\u{111}\u{1b0}\u{1edd}ng", "DUONG", "\u{111}uong"] {
        assert_eq!(vec![vi.clone()], hits(s, q), "{q}");
    }
    assert_eq!(vec![mixed.clone()], hits(s, "windows11"));
    assert_eq!(vec![mixed], hits(s, "\u{7528}Windows"));
    let sound = s.add_audio_capture(&audio(Utc::now(), "\u{6211}\u{4eec}\u{5f00}\u{4f1a}\u{5427}", "teams.exe")).expect("audio");
    assert_eq!(vec![sound], hits(s, "\u{5f00}\u{4f1a}"));
    assert_eq!("\u{660e}\u{5929}\u{7684}\u{4f1a}\u{8bae}\u{6539}\u{5230}\u{4e0b}\u{5348}", s.get(&zh).expect("get").expect("row").text);
    assert_eq!(0, s.text_index_backlog().expect("backlog"), "new rows need no rebuild");
    assert_eq!(Some("\"a\" OR \"\u{4f1a} \u{8bae}\"* OR \"\u{4f1a}\u{8bae}\"*"), EncryptedStore::fts_query("a \u{4f1a}\u{8bae}").as_deref());
}

#[test]
fn thai_lao_and_khmer_words_with_marks_are_found_b9() {
    let _why = br_testwhy::why!("0.7.1 B9 review: vowel and tone marks were dropped from the index and cut the query, so a common Thai word returned nearly every Thai capture; each mark is indexed as its own word and stays in the phrase");
    let t = TempStore::new();
    let s = t.store();
    let water = add_text(s, 1, "A", "ดื่มน้ำเย็น");
    let meeting = add_text(s, 2, "B", "ประชุมวันจันทร์");
    let movie = add_text(s, 3, "C", "ดูหนัง");
    add_text(s, 4, "D", "อากาศเด็ดขาด");
    let lao = add_text(s, 5, "E", "ດື່ມນ້ຳເຢັນ");
    add_text(s, 6, "F", "ນາ");
    let khmer = add_text(s, 7, "G", "ខ្ញុំរៀនភាសាខ្មែរ");
    add_text(s, 8, "H", "ខរមក");
    let kana = add_text(s, 9, "I", "か\u{3099}っこう");
    add_text(s, 10, "J", "かっこう");
    for (q, want) in [
        ("น้ำ", &water),
        ("ดู", &movie),
        ("วันจันทร์", &meeting),
        ("ນ້ຳ", &lao),
        ("ខ្មែរ", &khmer),
        ("か\u{3099}", &kana),
    ] {
        assert_eq!(vec![want.clone()], hits(s, q), "{q}");
    }
    assert!(hits(s, "นำ").is_empty(), "a word without the tone mark is another word");
}

#[test]
fn korean_parts_wide_letters_and_emoji_are_found_s21_c9() {
    let _why = br_testwhy::why!("sweep21 C9: a Korean word inside a longer one, full-width Latin letters and emoji were never found; Hangul is indexed letter by letter, wide forms as plain ones and each emoji as its own word");
    let t = TempStore::new();
    let s = t.store();
    let minutes = add_text(s, 1, "A", "주간회의록");
    let wide = add_text(s, 2, "B", "ＡＢＣ会社 １２３");
    let party = add_text(s, 3, "C", "release done 🎉");
    let heart = add_text(s, 4, "D", "thanks ❤\u{fe0f} 👍🏽");
    let family = add_text(s, 5, "E", "👨\u{200d}👩\u{200d}👧");
    let kana = add_text(s, 6, "F", "ｶﾞｲﾄﾞ");
    let jamo = add_text(s, 7, "G", "\u{1112}\u{1161}\u{11ab}\u{1100}\u{1173}\u{11af}");
    let other = add_text(s, 8, "H", "record");
    for (q, want) in [
        ("회의록", &minutes),
        ("회의", &minutes),
        ("ABC", &wide),
        ("ａｂｃ", &wide),
        ("123", &wide),
        ("🎉", &party),
        ("done 🎉", &party),
        ("❤\u{fe0f}", &heart),
        ("❤", &heart),
        ("👍", &heart),
        ("👨\u{200d}👩\u{200d}👧", &family),
        ("ガイド", &kana),
        ("ｶﾞｲﾄﾞ", &kana),
        ("한글", &jamo),
        ("ｒｅｃｏｒｄ", &other),
    ] {
        assert_eq!(vec![want.clone()], hits(s, q), "{q}");
    }
    assert!(hits(s, "록회").is_empty(), "letters must be in the typed order");
    assert_eq!(vec![party], hits(s, "done🎉"));
    assert!(hits(s, "🚀").is_empty());
}

#[test]
fn a_store_of_0_7_1_is_reindexed_once_more_s21_c9() {
    let _why = br_testwhy::why!("sweep21 C9: rows indexed with the word splitting of 0.7.1 are queued one more time, stay searchable meanwhile, and a later start does not queue them again");
    let mut t = TempStore::new();
    let id = add_text(t.store(), 1, "A", "주간회의록 🎉");
    t.close();
    raw_conn(&t)
        .exec_batch(
            "UPDATE meta SET v='1' WHERE k='fts_split';
             DELETE FROM fts;
             INSERT INTO fts(rowid, title, app, text) SELECT rid, title, app, text FROM captures WHERE state = 1;",
        )
        .expect("0.7.1 store");
    t.reopen();
    assert_eq!(1, t.store().text_index_backlog().expect("backlog"));
    assert_eq!(vec![id.clone()], hits(t.store(), "주간회의록"));
    assert!(hits(t.store(), "회의록").is_empty());
    assert!(t.store().rebuild_text_index(Duration::from_secs(10)).expect("rebuild"));
    assert_eq!(vec![id.clone()], hits(t.store(), "회의록"));
    assert_eq!(vec![id], hits(t.store(), "🎉"));
    t.reopen();
    assert_eq!(0, t.store().text_index_backlog().expect("once"));
}

#[test]
fn an_old_store_is_reindexed_in_steps_without_losing_rows_b9() {
    let _why = br_testwhy::why!("0.7.1 B9: stores written before the new word splitting are reindexed once, in short steps that go on after a restart, with every row still searchable");
    let mut t = TempStore::new();
    let mut ids = Vec::new();
    for n in 0..200 {
        ids.push(add_text(t.store(), n + 1, "\u{4f1a}\u{8bae}\u{8bb0}\u{5f55}", "plain words"));
    }
    let latin = add_text(t.store(), 300, "Latin only", "plain words");
    ids.push(latin);
    t.close();
    raw_conn(&t).exec_batch(OLD_STORE).expect("old store");

    t.reopen();
    assert_eq!(201, t.store().text_index_backlog().expect("backlog"));
    assert!(hits(t.store(), "\u{8bb0}\u{5f55}").is_empty());
    assert_eq!(50, hits(t.store(), "\u{4f1a}\u{8bae}\u{8bb0}\u{5f55}").len(), "the whole run is found before the rebuild too");
    assert!(!t.store().rebuild_text_index(Duration::ZERO).expect("step"));
    let left = t.store().text_index_backlog().expect("left");
    assert!(left > 0 && left < 201, "{left}");
    let id = ids[199].clone();
    t.store().purge(&br_contracts::PurgeScope::for_id(&id)).expect("purge");

    t.reopen();
    assert_eq!(left, t.store().text_index_backlog().expect("resumed"), "a restart goes on where it stopped");
    assert!(t.store().rebuild_text_index(Duration::from_secs(60)).expect("rest"));
    assert_eq!(0, t.store().text_index_backlog().expect("done"));
    assert_eq!(50, hits(t.store(), "\u{8bb0}\u{5f55}").len());
    t.close();
    let c = raw_conn(&t);
    let count = |sql: &str| c.query_scalar_i64(sql, &[]).expect("count").unwrap_or(-1);
    assert_eq!(200, count("SELECT count(*) FROM fts"));
    assert_eq!(199, count("SELECT count(*) FROM fts WHERE fts MATCH '\"\u{8bb0} \u{5f55}\"'"));
    assert_eq!(200, count("SELECT count(*) FROM fts WHERE fts MATCH 'plain'"));
}

#[test]
fn rows_an_older_version_writes_later_are_reindexed_b9() {
    let _why = br_testwhy::why!("0.7.1 B9: 0.7.0 can open the same store and writes its rows with the old word splitting; triggers in the file queue them, so 0.7.1 finds words in them after the next start");
    let mut t = TempStore::new();
    add_text(t.store(), 1, "First", "one");
    t.close();
    {
        let c = raw_conn(&t);
        c.exec_batch(
            "INSERT INTO captures(id, ts, kind, app, app_lc, exe, title, text, monitor, width, height, dhash, duration_ms, state, has_keyframe, keep_keyframe, kf_month, site)
             SELECT 's_old', ts + 1, 0, app, app_lc, exe, '\u{4f1a}\u{8bae}\u{8bb0}\u{5f55}', 'x', 0, 1, 1, 0, 0, 0, 0, 0, NULL, '' FROM captures LIMIT 1;
             UPDATE captures SET state=1 WHERE id='s_old';
             INSERT INTO fts(rowid, title, app, text) SELECT rid, title, app, text FROM captures WHERE id='s_old';",
        )
        .expect("0.7.0 row");
    }
    t.reopen();
    assert_eq!(1, t.store().text_index_backlog().expect("backlog"));
    assert!(t.store().rebuild_text_index(Duration::from_secs(10)).expect("rebuild"));
    assert_eq!(vec!["s_old".to_string()], hits(t.store(), "\u{8bb0}\u{5f55}"));
}

#[test]
fn replay_frames_never_bring_back_the_re_read_offer_f1() {
    let _why = br_testwhy::why!("0.7.1 F1: replay frames were saved without a text model revision, so every saved replay brought back the offer to read older captures again; they are saved as not read, and rows from before are repaired once");
    let mut t = TempStore::new();
    let frame = NewReplayFrame {
        ts: Utc::now() - ChronoDuration::minutes(1),
        replay_id: "r1".to_string(),
        offset_ms: 0,
        app: "game.exe".to_string(),
        title: "Game".to_string(),
        monitor: 0,
        width: 64,
        height: 36,
        image: FAKE_WEBP.to_vec(),
        image_mime: "image/webp".to_string(),
        site: String::new(),
        captured_at: None,
    };
    let id = t.store().add_replay_frame(&frame).expect("frame");
    t.store().settle_without_vector(&id).expect("settle");
    assert_eq!(0, t.store().count_stale_ocr("cur@bbbbbbbbbbbb").expect("count"));
    add_text(t.store(), 5, "Screen", "read by an older model");
    t.close();
    raw_conn(&t)
        .exec_batch("UPDATE captures SET ocr_rev=NULL; DELETE FROM meta WHERE k='replay_ocr_rev';")
        .expect("old rows");
    t.reopen();
    assert_eq!(1, t.store().count_stale_ocr("cur@bbbbbbbbbbbb").expect("count"), "only the screen is offered");
}

#[test]
fn persian_and_arabic_letter_forms_find_each_other() {
    let _why = br_testwhy::why!("0.8.0 OCR 2.0: yeh and kaf exist as an Arabic and a Persian letter and Persian words can hold a zero-width joiner that OCR never returns, so a typed word missed the text on the screen; both forms are indexed as one, and Hindi words are not cut at a virama");
    let t = TempStore::new();
    let s = t.store();
    let arabic = add_text(s, 1, "Chat", "\u{643}\u{62a}\u{627}\u{628}\u{64a}");
    let persian = add_text(s, 2, "Mail", "\u{645}\u{6cc}\u{62e}\u{648}\u{627}\u{647}\u{645}");
    let hindi = add_text(s, 3, "Web", "\u{915}\u{94d}\u{92f}\u{93e} \u{939}\u{948}");
    add_text(s, 4, "Web", "\u{92f}\u{93e}\u{926}");
    assert_eq!(vec![arabic], hits(s, "\u{6a9}\u{62a}\u{627}\u{628}\u{6cc}"));
    assert_eq!(vec![persian], hits(s, "\u{645}\u{6cc}\u{200c}\u{62e}\u{648}\u{627}\u{647}\u{645}"));
    assert_eq!(vec![hindi], hits(s, "\u{915}\u{94d}\u{92f}\u{93e}"));
}
