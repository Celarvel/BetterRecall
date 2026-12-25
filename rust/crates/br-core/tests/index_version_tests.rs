// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Index version: releases of our search model with the same number share their vectors, a higher number indexes again, a history with a higher number than the app is not touched.

mod common;

use std::fs;

use br_contracts::embedding_models::{INDEX_VERSION, MODEL_ID_BETTERRECALL_1_0, index_version_of};
use br_contracts::{DataPaths, EmbeddingInfo, SearchMode};
use br_core::store::index_version::{INDEX_VERSION_KEY, META_REINDEX_ACTIVE, REINDEX_EMBED_ONLY};
use br_core::{EncryptedStore, StoreError};
use chrono::{Duration, Utc};
use common::{TempStore, audio, find, raw_conn, screen, vec_seeded, vec_seeded_dim};

fn own(revision: &str) -> EmbeddingInfo {
    EmbeddingInfo {
        model_id: MODEL_ID_BETTERRECALL_1_0.to_string(),
        revision: revision.to_string(),
        dim: 768,
        text_revision: None,
        text_only: false,
    }
}

fn other(revision: &str) -> EmbeddingInfo {
    EmbeddingInfo { model_id: "someone/other-model".to_string(), ..own(revision) }
}

fn fill(s: &EncryptedStore, space: &EmbeddingInfo, from: i32, rows: i32) -> Vec<String> {
    let ids: Vec<String> = (from..from + rows)
        .map(|i| {
            let ts = Utc::now() - Duration::hours(5) + Duration::minutes(i64::from(i));
            if i % 3 == 2 {
                s.add_audio_capture(&audio(ts, &format!("needle{i} spoken"), "teams.exe")).unwrap()
            } else {
                let mut c = screen(ts, "code.exe", &format!("window {i}"), true);
                c.text = Some(format!("needle{i} on screen"));
                s.add_screen_capture(&c).unwrap()
            }
        })
        .collect();
    let _ = s.take_pending_embeddings(rows as usize + 5).unwrap();
    for (i, id) in ids.iter().enumerate() {
        s.set_embedding(id, &vec_seeded_dim(from + i as i32, space.dim as usize), space).unwrap();
    }
    ids
}

fn as_app(t: &mut TempStore, app: i32) -> Result<(), StoreError> {
    t.close();
    let k = t.key.clone();
    t.store = Some(EncryptedStore::open_as_index_version(t.home.path(), move || k.clone(), app)?);
    Ok(())
}

fn found(s: &EncryptedStore, seed: i32, id: &str) -> bool {
    find(s, "", &vec_seeded(seed), SearchMode::Vector, 5, 1 << 20).results.first().is_some_and(|h| h.id == id)
}

fn vectors_of(t: &TempStore, revision: &str) -> i64 {
    raw_conn(t)
        .query_scalar_i64(&format!("SELECT count(*) FROM vectors WHERE revision='{revision}'"), &[])
        .unwrap()
        .unwrap()
}

#[test]
fn releases_with_the_same_number_never_index_again() {
    let _why = br_testwhy::why!("D-52: a history from before the index version, with vectors of two releases of our model, offered a re-index; missing number = 1 and all of our vectors of version 1 are used as they are");
    let mut t = TempStore::new();
    t.store().ensure_embedding_space(&own("rev-1.0")).unwrap();
    let ids = fill(t.store(), &own("rev-1.0"), 0, 6);
    t.store().ensure_embedding_space(&own("rev-1.1")).unwrap();
    let later = fill(t.store(), &own("rev-1.1"), 6, 6);
    assert_eq!(6, t.store().count_stale_vectors().unwrap(), "that is what the old rule says");
    t.reopen();
    assert_eq!(None, t.store().get_meta(INDEX_VERSION_KEY).unwrap());

    let label = t.store().ensure_own_space(&own("rev-1.2"), 1).unwrap();

    assert_eq!("rev-1.1", label.revision, "the label of the history stays");
    assert_eq!(0, t.store().count_stale_vectors().unwrap());
    assert_eq!(0, t.store().pending_embedding_count().unwrap());
    assert_eq!(None, t.store().get_meta(META_REINDEX_ACTIVE).unwrap());
    assert_eq!(Some("1".to_string()), t.store().get_meta(INDEX_VERSION_KEY).unwrap());
    assert!(found(t.store(), 0, &ids[0]) && found(t.store(), 9, &later[3]));

    let new = fill(t.store(), &label, 12, 3);
    assert!(found(t.store(), 12, &new[0]));
    t.reopen();
    t.store().ensure_own_space(&own("rev-1.3"), 1).unwrap();
    assert_eq!(0, t.store().count_stale_vectors().unwrap());
    assert!(found(t.store(), 0, &ids[0]) && found(t.store(), 12, &new[0]));
}

#[test]
fn a_model_of_someone_else_keeps_the_old_rule() {
    let _why = br_testwhy::why!("D-52: the index version is for our own models only; another model still offers a re-index with every revision, and coming back to ours finds its vectors again");
    let t = TempStore::new();
    assert_eq!(None, index_version_of("someone/other-model", Some(7)));
    assert_eq!(None, index_version_of("google/embeddinggemma-2", None));
    assert_eq!(Some(1), index_version_of(MODEL_ID_BETTERRECALL_1_0, None));
    let label = t.store().ensure_own_space(&own("rev-1.1"), 1).unwrap();
    let ids = fill(t.store(), &label, 0, 4);
    t.store().ensure_embedding_space(&other("a")).unwrap();
    assert_eq!(4, t.store().count_stale_vectors().unwrap());
    fill(t.store(), &other("a"), 4, 2);
    t.store().ensure_embedding_space(&other("b")).unwrap();
    assert_eq!(6, t.store().count_stale_vectors().unwrap());

    t.store().ensure_own_space(&own("rev-1.2"), 1).unwrap();

    assert_eq!(2, t.store().count_stale_vectors().unwrap(), "only the rows of the other model");
    assert!(found(t.store(), 1, &ids[1]));
    assert_eq!(None, t.store().get_meta(META_REINDEX_ACTIVE).unwrap(), "leaving another model is offered, not started");
}

#[test]
fn a_higher_number_indexes_again_and_survives_a_crash() {
    let _why = br_testwhy::why!("D-52: a raised index version indexes the whole history again; a stop in the middle goes on with the rest, text search finds everything meanwhile, no row is lost");
    let mut t = TempStore::new();
    let v1 = t.store().ensure_own_space(&own("rev-1.2"), 1).unwrap();
    let ids = fill(t.store(), &v1, 0, 9);
    as_app(&mut t, 2).unwrap();

    let old_model = t.store().ensure_own_space(&own("rev-1.2"), 1).unwrap();
    assert_eq!(1, t.store().index_version().unwrap(), "the new app with the old model works on");
    assert_eq!((v1.clone(), 0), (old_model, t.store().count_stale_vectors().unwrap()));

    let v2 = t.store().ensure_own_space(&own("rev-2.0"), 2).unwrap();
    assert_eq!(2, t.store().index_version().unwrap());
    assert_eq!(9, t.store().count_stale_vectors().unwrap());
    assert_eq!(Some(REINDEX_EMBED_ONLY.to_string()), t.store().get_meta(META_REINDEX_ACTIVE).unwrap());
    assert_eq!(9, t.store().queue_stale_vectors().unwrap());
    let some = t.store().take_pending_embeddings(4).unwrap();
    for j in &some {
        t.store().set_embedding(&j.id, &vec_seeded(500), &v2).unwrap();
    }

    as_app(&mut t, 2).unwrap();
    let again = t.store().ensure_own_space(&own("rev-2.1"), 2).unwrap();
    assert_eq!(v2, again, "a later release of version 2 goes on in the same place");
    assert_eq!(5, t.store().count_stale_vectors().unwrap());
    assert_eq!(Some(REINDEX_EMBED_ONLY.to_string()), t.store().get_meta(META_REINDEX_ACTIVE).unwrap());
    for (i, id) in ids.iter().enumerate() {
        let hits = find(t.store(), &format!("needle{i}"), &[], SearchMode::Text, 5, 1 << 20);
        assert_eq!(vec![id.clone()], hits.results.iter().map(|h| h.id.clone()).collect::<Vec<_>>());
    }
    t.store().queue_stale_vectors().unwrap();
    for j in t.store().take_pending_embeddings(20).unwrap() {
        t.store().set_embedding(&j.id, &vec_seeded(600), &again).unwrap();
    }
    assert_eq!(0, t.store().count_stale_vectors().unwrap());
    assert_eq!((9, 9), (t.store().stats().unwrap().rows, vectors_of(&t, "index-2")));
}

#[test]
fn a_model_that_does_not_fit_changes_nothing() {
    let _why = br_testwhy::why!("D-52: a manifest on disk must not raise the index version, and an older model must not write into a newer index; both are refused and search goes by text");
    let mut t = TempStore::new();
    let v1 = t.store().ensure_own_space(&own("rev-1.2"), 1).unwrap();
    let ids = fill(t.store(), &v1, 0, 3);
    assert!(matches!(
        t.store().ensure_own_space(&own("rev-9"), INDEX_VERSION + 1),
        Err(StoreError::IndexModel { model, history: 1, .. }) if model == INDEX_VERSION + 1
    ));
    assert_eq!((1, Some(v1.clone())), (t.store().index_version().unwrap(), t.store().space()));
    let hits = |s: &EncryptedStore, q: &str| find(s, q, &vec_seeded(0), SearchMode::Hybrid, 5, 1 << 20).results.len();
    assert_eq!((0, 1), (hits(t.store(), "nothing"), hits(t.store(), "needle1")));
    t.store().ensure_own_space(&own("rev-1.2"), 1).unwrap();
    assert!(found(t.store(), 1, &ids[1]));

    as_app(&mut t, 2).unwrap();
    let v2 = t.store().ensure_own_space(&own("rev-2.0"), 2).unwrap();
    for version in [1, 0, -3] {
        assert!(matches!(t.store().ensure_own_space(&own("rev-1.2"), version), Err(StoreError::IndexModel { .. })));
    }
    assert_eq!((2, Some(v2)), (t.store().index_version().unwrap(), t.store().space()));
}

#[test]
fn a_newer_number_or_an_unreadable_label_leaves_every_byte_alone() {
    let _why = br_testwhy::why!("D-53 e: an app with a lower index version than the history must not write, delete or index anything; the store refuses before its first write and opens again for the newer app");
    let newer = (INDEX_VERSION + 1).to_string();
    let space = |revision: &str| format!("{MODEL_ID_BETTERRECALL_1_0}\n{revision}\n768");
    for (number, label) in [(newer.as_str(), "rev-1.2".to_string()), ("0", format!("index-{newer}")), ("", "index-x".to_string())] {
        let mut t = TempStore::new();
        let v1 = t.store().ensure_own_space(&own("rev-1.2"), 1).unwrap();
        fill(t.store(), &v1, 0, 3);
        t.store().set_meta(INDEX_VERSION_KEY, Some(number)).unwrap();
        t.store().set_meta("space", Some(&space(&label))).unwrap();
        raw_conn(&t).exec_batch("PRAGMA user_version=5").unwrap();
        let db = DataPaths::store_db(t.home.path());
        let wal = db.with_extension("db-wal");
        let keep = t.home.path().join("copy");
        fs::create_dir(&keep).unwrap();
        fs::copy(&db, keep.join("db")).unwrap();
        fs::copy(&wal, keep.join("wal")).unwrap();
        t.close();
        fs::copy(keep.join("db"), &db).unwrap();
        fs::copy(keep.join("wal"), &wal).unwrap();
        assert!(fs::metadata(&wal).unwrap().len() > 0, "like after a crash: the log still holds the last changes");

        let k = t.key.clone();
        let res = EncryptedStore::open(t.home.path(), move || k.clone(), None);

        let want = (label != "index-x").then_some(INDEX_VERSION + 1);
        assert!(matches!(res, Err(StoreError::NewerIndex { history, app: INDEX_VERSION }) if history == want), "{number:?}");
        assert_eq!(fs::read(keep.join("db")).unwrap(), fs::read(&db).unwrap(), "{number:?}: store.db changed");
        assert_eq!(fs::read(keep.join("wal")).unwrap(), fs::read(&wal).unwrap(), "{number:?}: the log changed");
        if want.is_some() {
            as_app(&mut t, INDEX_VERSION + 1).unwrap();
            assert_eq!(3, t.store().stats().unwrap().rows);
        }
    }
}

#[test]
fn a_damaged_or_missing_number_comes_from_the_labels() {
    let _why = br_testwhy::why!("review of U2, 2 and 3: one damaged number locked a healthy history for good, and a missing one on a version 2 history counted as 1 and mixed both generations; the labels index-N are the lower limit, any other label is 1, and the next model writes the number again");
    for number in [None, Some(""), Some("0"), Some(" 1"), Some("1 "), Some("-1"), Some("1x"), Some("99999999999")] {
        let mut t = TempStore::new();
        let v1 = t.store().ensure_own_space(&own("rev-1.2"), 1).unwrap();
        let ids = fill(t.store(), &v1, 0, 3);
        t.store().set_meta(INDEX_VERSION_KEY, number).unwrap();
        as_app(&mut t, 1).unwrap();
        assert_eq!(1, t.store().index_version().unwrap(), "{number:?}");
        t.store().ensure_own_space(&own("rev-1.2"), 1).unwrap();
        assert!(found(t.store(), 1, &ids[1]), "{number:?}");
        assert_eq!(Some("1".to_string()), t.store().get_meta(INDEX_VERSION_KEY).unwrap(), "{number:?}: repaired");

        as_app(&mut t, 2).unwrap();
        let v2 = t.store().ensure_own_space(&own("rev-2.0"), 2).unwrap();
        fill(t.store(), &v2, 3, 3);
        t.store().set_meta(INDEX_VERSION_KEY, number).unwrap();
        as_app(&mut t, 2).unwrap();
        assert_eq!(2, t.store().index_version().unwrap(), "{number:?}");
        assert!(matches!(t.store().ensure_own_space(&own("rev-1.2"), 1), Err(StoreError::IndexModel { history: 2, .. })));

        t.store().set_meta("space", None).unwrap();
        assert!(matches!(as_app(&mut t, 1), Err(StoreError::NewerIndex { history: Some(2), app: 1 })), "{number:?}: a row is enough");
        as_app(&mut t, 2).unwrap();
        assert_eq!((3, 3), (vectors_of(&t, "index-2"), vectors_of(&t, &v1.revision)), "{number:?}: nothing joined");
    }
}

#[test]
fn a_raise_that_cannot_be_written_never_compares_two_generations() {
    let _why = br_testwhy::why!("review of U2, 4: on a full disk the raise failed after the new model was in use, and its vectors were compared with the old ones; search goes by text until the raise is written");
    let mut t = TempStore::new();
    let v1 = t.store().ensure_own_space(&own("rev-1.2"), 1).unwrap();
    let ids = fill(t.store(), &v1, 0, 3);
    as_app(&mut t, 2).unwrap();
    t.store().ensure_own_space(&own("rev-1.2"), 1).unwrap();
    assert!(found(t.store(), 1, &ids[1]));
    raw_conn(&t)
        .exec_batch("CREATE TRIGGER full BEFORE INSERT ON meta WHEN new.k = 'index_version' BEGIN SELECT RAISE(ABORT, 'disk full'); END")
        .unwrap();
    assert!(t.store().ensure_own_space(&own("rev-2.0"), 2).is_err());
    assert_eq!((1, Some(v1)), (t.store().index_version().unwrap(), t.store().space()));
    assert!(!found(t.store(), 1, &ids[1]), "by text only");
    raw_conn(&t).exec_batch("DROP TRIGGER full").unwrap();
    let v2 = t.store().ensure_own_space(&own("rev-2.0"), 2).unwrap();
    let new = fill(t.store(), &v2, 3, 2);
    assert_eq!(2, t.store().index_version().unwrap());
    assert!(found(t.store(), 4, &new[1]));
}

#[test]
fn joined_vectors_of_another_length_are_fitted() {
    let _why = br_testwhy::why!("D-52: vectors left over from another index.dim join version 1 too; longer ones are shortened, shorter ones are queued, nothing else is");
    let t = TempStore::new();
    let long = own("rev-1.0");
    t.store().ensure_embedding_space(&long).unwrap();
    let ids = fill(t.store(), &long, 0, 3);
    let short = EmbeddingInfo { dim: 256, ..own("rev-1.1") };
    t.store().ensure_embedding_space(&short).unwrap();
    fill(t.store(), &short, 3, 3);
    let mid = EmbeddingInfo { dim: 512, ..own("rev-1.2") };
    t.store().ensure_own_space(&mid, 1).unwrap();
    assert_eq!(0, t.store().count_stale_vectors().unwrap());
    assert_eq!(3, t.store().pending_embedding_count().unwrap(), "only the short ones");
    let q = vec_seeded(1)[..512].to_vec();
    assert!(find(t.store(), "", &q, SearchMode::Vector, 5, 1 << 20).results.first().is_some_and(|h| h.id == ids[1]));
}
