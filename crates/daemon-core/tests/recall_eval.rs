#![cfg(feature = "test-util")]

#[path = "recall_eval/library.rs"]
mod library;

use std::collections::BTreeMap;
use std::path::PathBuf;

use metheus_daemon_core::embedder::Embedder;
use metheus_daemon_core::recall::{LookupScope, Recall, RecallScope, SearchMode};
use metheus_daemon_core::store::Store;
use serde::Deserialize;
use tokio::runtime::Handle;
use uuid::Uuid;

#[derive(Deserialize)]
struct Fixture {
    bots: Vec<String>,
    messages: Vec<FixtureMessage>,
    queries: Vec<FixtureQuery>,
}

#[derive(Deserialize)]
struct FixtureMessage {
    id: usize,
    bot: String,
    text: String,
}

#[derive(Deserialize)]
struct FixtureQuery {
    kind: String,
    bot: String,
    scope: String,
    text: String,
    expected: Vec<usize>,
}

fn load_fixture() -> Fixture {
    serde_json::from_str(include_str!("fixtures/recall_bilingual_eval.json"))
        .expect("parse bilingual recall eval fixture")
}

async fn seed_fixture(store: &Store, fixture: &Fixture) -> (BTreeMap<String, Uuid>, Vec<i64>, i64) {
    let mut bots = BTreeMap::new();
    for name in &fixture.bots {
        let bot = store
            .create_bot(name.clone())
            .await
            .expect("create fixture bot");
        bots.insert(name.clone(), bot.id);
    }
    let mut message_ids = vec![0_i64; fixture.messages.len()];
    let mut max_id = 0_i64;
    for msg in &fixture.messages {
        let bot_id = bots[&msg.bot];
        let (_, id) = store
            .commit_reply(
                bot_id,
                Uuid::new_v4(),
                msg.text.clone().into(),
                None,
                Default::default(),
            )
            .await
            .expect("commit fixture message");
        message_ids[msg.id] = id;
        max_id = max_id.max(id);
    }
    (bots, message_ids, max_id)
}

fn lookup_scope(scope: &str) -> LookupScope {
    match scope {
        "current_bot" => LookupScope::CurrentBot,
        "source_bot" => LookupScope::SourceBot,
        other => panic!("unexpected scope in fixture: {other}"),
    }
}

#[tokio::test]
async fn lexical_only_bilingual_recall_eval() {
    let fixture = load_fixture();
    let file = tempfile::NamedTempFile::new().expect("create eval db");
    let store = Store::open(file.path()).expect("open eval store");
    let (bots, message_ids, through) = seed_fixture(&store, &fixture).await;
    let recall = Recall::start(&Handle::current(), None, store);

    let mut per_kind: BTreeMap<&str, (usize, usize, usize)> = BTreeMap::new();
    let mut negative_total = 0_usize;
    let mut negative_fp = 0_usize;

    for query in &fixture.queries {
        let scope = RecallScope {
            bot_id: bots[&query.bot],
            through,
        };
        let outcome = recall
            .query(scope, lookup_scope(&query.scope), &query.text)
            .await
            .expect("lexical recall query succeeds without model");
        assert_eq!(outcome.mode, SearchMode::LexicalOnly);
        let hits = serde_json::to_value(&outcome.messages).expect("serialize hits");
        let hits = hits.as_array().expect("hits array");

        if query.expected.is_empty() {
            negative_total += 1;
            if !hits.is_empty() {
                negative_fp += 1;
            }
            continue;
        }
        let expected_ids: Vec<i64> = query.expected.iter().map(|&idx| message_ids[idx]).collect();
        let rank = hits.iter().position(|hit| {
            hit["message_id"]
                .as_i64()
                .is_some_and(|id| expected_ids.contains(&id))
        });
        let entry = per_kind.entry(&query.kind).or_insert((0, 0, 0));
        entry.0 += 1;
        if rank == Some(0) {
            entry.1 += 1;
        }
        if rank.is_some() {
            entry.2 += 1;
        }
        if query.text.contains("CANARY-909-X") {
            let first = hits.first().expect("long message hit");
            assert!(
                first["start_byte"].as_u64().unwrap_or(0) > 0,
                "lexical passage selector zooms into later passage: {first}"
            );
            assert_eq!(first["truncated"], true);
        }
    }

    assert_eq!(
        negative_fp, 0,
        "lexical-only source_bot must have 0 false positives on {negative_total} unrelated queries"
    );
    for required in [
        "cjk_adjacent_code",
        "en_code",
        "zh_short_keyword",
        "numeric_prose",
    ] {
        let (total, r1, r5) = per_kind[required];
        assert_eq!(
            r1, total,
            "lexical-only {required} expected 100% Recall@1, got {r1}/{total} (R@5={r5}/{total})"
        );
    }
}

#[tokio::test]
#[ignore = "requires the verified Recall model in METHEUS_AGENT_RECALL_TEST_MODEL_DIR"]
async fn bilingual_recall_eval_compares_lexical_vector_and_hybrid() {
    let model_dir = std::env::var_os("METHEUS_AGENT_RECALL_TEST_MODEL_DIR")
        .map(PathBuf::from)
        .expect("provide METHEUS_AGENT_RECALL_TEST_MODEL_DIR");
    let fixture = load_fixture();
    let file = tempfile::NamedTempFile::new().expect("create eval db");
    let store = Store::open(file.path()).expect("open eval store");
    let (bots, message_ids, through) = seed_fixture(&store, &fixture).await;

    let lexical_recall = Recall::start(&Handle::current(), None, store.clone());
    let location = Some(metheus_daemon_core::recall_assets::ModelLocation::local(
        model_dir,
    ));
    let embedder = Embedder::start(&Handle::current(), location);
    assert!(
        embedder.wait_ready().await,
        "Recall ONNX model must become ready"
    );
    let hybrid_recall = Recall::with_embedder(&Handle::current(), embedder.clone(), store.clone());
    library::check_shared_embedder(&store, hybrid_recall.embedder())
        .await
        .unwrap();

    // Pre-encode every message once to compute pure vector-only baseline for direct comparison.
    let mut msg_vecs: Vec<[f32; 384]> = Vec::with_capacity(fixture.messages.len());
    for msg in &fixture.messages {
        let v = embedder
            .embed_passage(msg.text.clone())
            .await
            .expect("embed passage");
        msg_vecs.push(v);
    }

    #[derive(Default)]
    struct Stats {
        total: usize,
        r1: usize,
        r5: usize,
        mrr: f64,
    }
    let mut lex_stats: BTreeMap<String, Stats> = BTreeMap::new();
    let mut vec_stats: BTreeMap<String, Stats> = BTreeMap::new();
    let mut hyb_stats: BTreeMap<String, Stats> = BTreeMap::new();
    let mut lex_neg_fp = 0_usize;
    let mut vec_neg_fp_080 = 0_usize;
    let mut hyb_neg_fp = 0_usize;
    let mut neg_total = 0_usize;

    let mut hybrid_misses = Vec::new();
    let mut hybrid_fps = Vec::new();

    for query in &fixture.queries {
        let caller_bot = bots[&query.bot];
        let scope = RecallScope {
            bot_id: caller_bot,
            through,
        };
        let lookup = lookup_scope(&query.scope);

        let lex_out = lexical_recall
            .query(scope, lookup, &query.text)
            .await
            .expect("lexical query");
        let hyb_out = hybrid_recall
            .query(scope, lookup, &query.text)
            .await
            .expect("hybrid query");
        assert_eq!(hyb_out.mode, SearchMode::Hybrid);

        let qvec = embedder
            .embed_query(query.text.clone())
            .await
            .expect("embed query");
        let mut pure_vec: Vec<(f32, usize)> = fixture
            .messages
            .iter()
            .enumerate()
            .filter(|(_, m)| match lookup {
                LookupScope::CurrentBot => m.bot == query.bot,
                LookupScope::SourceBot => m.bot != query.bot,
            })
            .map(|(idx, _)| {
                let sim: f32 = msg_vecs[idx]
                    .iter()
                    .zip(qvec.iter())
                    .map(|(a, b)| a * b)
                    .sum();
                (sim, idx)
            })
            .collect();
        pure_vec.sort_by(|a, b| b.0.total_cmp(&a.0));
        let limit = match lookup {
            LookupScope::CurrentBot => 5,
            LookupScope::SourceBot => 3,
        };
        pure_vec.truncate(limit);

        let lex_hits = serde_json::to_value(&lex_out.messages).unwrap();
        let lex_hits = lex_hits.as_array().unwrap();
        let hyb_hits = serde_json::to_value(&hyb_out.messages).unwrap();
        let hyb_hits = hyb_hits.as_array().unwrap();

        if query.expected.is_empty() {
            neg_total += 1;
            if !lex_hits.is_empty() {
                lex_neg_fp += 1;
            }
            if pure_vec.first().is_some_and(|(sim, _)| *sim >= 0.8) {
                vec_neg_fp_080 += 1;
            }
            if !hyb_hits.is_empty() {
                hyb_neg_fp += 1;
                hybrid_fps.push(format!(
                    "{} -> top_sim={:.3} hits={hyb_hits:?}",
                    query.text,
                    pure_vec.first().map_or(0.0, |(s, _)| *s)
                ));
            }
            continue;
        }

        let expected_ids: Vec<i64> = query.expected.iter().map(|&idx| message_ids[idx]).collect();
        let record = |map: &mut BTreeMap<String, Stats>, kind: &str, rank: Option<usize>| {
            let s = map.entry(kind.to_owned()).or_default();
            s.total += 1;
            if rank == Some(0) {
                s.r1 += 1;
            }
            if rank.is_some() {
                s.r5 += 1;
            }
            if let Some(r) = rank {
                s.mrr += 1.0 / (r as f64 + 1.0);
            }
        };

        let lex_rank = lex_hits.iter().position(|h| {
            h["message_id"]
                .as_i64()
                .is_some_and(|id| expected_ids.contains(&id))
        });
        let vec_rank = pure_vec
            .iter()
            .filter(|(sim, _)| matches!(lookup, LookupScope::CurrentBot) || *sim >= 0.8)
            .position(|(_, idx)| query.expected.contains(idx));
        let hyb_rank = hyb_hits.iter().position(|h| {
            h["message_id"]
                .as_i64()
                .is_some_and(|id| expected_ids.contains(&id))
        });

        record(&mut lex_stats, &query.kind, lex_rank);
        record(&mut vec_stats, &query.kind, vec_rank);
        record(&mut hyb_stats, &query.kind, hyb_rank);

        if hyb_rank != Some(0) {
            hybrid_misses.push(format!(
                "[{}] '{}' expected={:?} hyb_rank={:?} vec_top={:?}",
                query.kind,
                query.text,
                query.expected,
                hyb_rank,
                pure_vec.first()
            ));
        }
    }

    let summarize = |map: &BTreeMap<String, Stats>| -> (usize, usize, usize, f64) {
        let mut t = 0;
        let mut r1 = 0;
        let mut r5 = 0;
        let mut mrr = 0.0;
        for s in map.values() {
            t += s.total;
            r1 += s.r1;
            r5 += s.r5;
            mrr += s.mrr;
        }
        (t, r1, r5, mrr / t.max(1) as f64)
    };

    println!(
        "\n=== Bilingual Recall Evaluation (51 messages, {} queries) ===",
        fixture.queries.len()
    );
    println!(
        "{:<22} | {:^15} | {:^15} | {:^15}",
        "Category", "Lexical R@1/R@5", "Vector R@1/R@5", "Hybrid R@1/R@5"
    );
    println!("{}", "-".repeat(76));
    for kind in hyb_stats.keys() {
        let l = &lex_stats[kind];
        let v = &vec_stats[kind];
        let h = &hyb_stats[kind];
        println!(
            "{:<22} | {:>2}/{:<2}  {:>2}/{:<2}    | {:>2}/{:<2}  {:>2}/{:<2}    | {:>2}/{:<2}  {:>2}/{:<2}",
            kind,
            l.r1,
            l.total,
            l.r5,
            l.total,
            v.r1,
            v.total,
            v.r5,
            v.total,
            h.r1,
            h.total,
            h.r5,
            h.total
        );
    }
    let (lt, lr1, lr5, lmrr) = summarize(&lex_stats);
    let (vt, vr1, vr5, vmrr) = summarize(&vec_stats);
    let (ht, hr1, hr5, hmrr) = summarize(&hyb_stats);
    println!("{}", "-".repeat(76));
    println!(
        "OVERALL POSITIVE ({ht}):\n  Lexical : R@1={lr1}/{lt} ({:.1}%)  R@5={lr5}/{lt} ({:.1}%)  MRR={lmrr:.3}\n  Vector  : R@1={vr1}/{vt} ({:.1}%)  R@5={vr5}/{vt} ({:.1}%)  MRR={vmrr:.3}\n  Hybrid  : R@1={hr1}/{ht} ({:.1}%)  R@5={hr5}/{ht} ({:.1}%)  MRR={hmrr:.3}",
        100.0 * lr1 as f64 / lt as f64,
        100.0 * lr5 as f64 / lt as f64,
        100.0 * vr1 as f64 / vt as f64,
        100.0 * vr5 as f64 / vt as f64,
        100.0 * hr1 as f64 / ht as f64,
        100.0 * hr5 as f64 / ht as f64,
    );
    println!(
        "SOURCE_BOT NEGATIVE FALSE POSITIVES ({neg_total} unrelated queries):\n  Lexical: {lex_neg_fp}/{neg_total}\n  Vector (>=0.8): {vec_neg_fp_080}/{neg_total}\n  Hybrid : {hyb_neg_fp}/{neg_total}"
    );
    if !hybrid_misses.is_empty() {
        println!("Hybrid non-R@1 details:\n  {}", hybrid_misses.join("\n  "));
    }
    if !hybrid_fps.is_empty() {
        println!("Hybrid negative FPs:\n  {}", hybrid_fps.join("\n  "));
    }

    assert!(
        hr1 >= vr1 && hr1 >= lr1,
        "Hybrid R@1 ({hr1}/{ht}) should be at least as high as Vector ({vr1}/{vt}) and Lexical ({lr1}/{lt})"
    );
    assert!(
        hr5 >= vr5 && hr5 >= lr5 && (hr5 as f64 / ht as f64) >= 0.92,
        "Hybrid R@5 ({hr5}/{ht}) should outperform Vector ({vr5}/{vt}) and Lexical ({lr5}/{lt}) and be >= 92%"
    );
    assert!(
        hmrr >= vmrr && hmrr >= lmrr,
        "Hybrid MRR ({hmrr:.3}) should outperform Vector ({vmrr:.3}) and Lexical ({lmrr:.3})"
    );
    assert_eq!(
        hyb_neg_fp, 0,
        "Hybrid source_bot should have 0 false positives on {neg_total} unrelated queries"
    );
}
