use super::*;
mod links;
use crate::store::knowledge::{
    BotLibrary, EmbeddingProvider, KnowledgeIndex, TEXT_PARSER_VERSION, tests::upload_and_parse,
};
use futures::future::BoxFuture;
use serde_json::{Value, json};
use tokio::time::{Duration, timeout};

const MINUTES: &str = "# Opening\nAttendance\n# Agenda\nReports\n# Accounts\nExpenses\n# Election\nBallots close Friday.\n# Closing\nAdjourned";

struct Minutes {
    session: Session,
    owner: BotLibrary,
    sender: Uuid,
    recipient: Uuid,
    home: metheus_daemon_instance::LockedDaemonHome,
    directory: tempfile::TempDir,
}

impl Minutes {
    async fn recover(
        directory: &tempfile::TempDir,
        home: &metheus_daemon_instance::LockedDaemonHome,
        workspace: Option<std::path::PathBuf>,
    ) -> Result<Store> {
        use crate::store::{schema, vault};
        let store = Store::recover_on_startup(
            schema::open(&directory.path().join("main.db"))?,
            schema::open_knowledge(&directory.path().join("knowledge.db"))?,
            vault::KeySource::Fixture,
        )?;
        store.recover_library_deletions(home).await?;
        store.bind_library_workspace(workspace).await?;
        Ok(store)
    }

    async fn open() -> Result<Self> {
        let directory = tempfile::tempdir()?;
        let home = metheus_daemon_instance::DaemonHome::at(directory.path())?.lock()?;
        std::fs::File::create(directory.path().join("main.db"))?;
        std::fs::File::create(directory.path().join("knowledge.db"))?;
        let session = Session::start(Self::recover(&directory, &home, None).await?).await?;
        let sender = session.store.create_bot("Sender".into()).await?.id;
        let recipient = session.store.create_bot("Reader".into()).await?.id;
        Ok(Self {
            owner: session.store.knowledge_index(recipient),
            session,
            sender,
            recipient,
            home,
            directory,
        })
    }

    async fn embed(&self, store: &Store, id: Uuid) -> Result<()> {
        let wait = async {
            while self.owner.document(id).await?.unwrap().1.embed_status != "ready" {
                tokio::task::yield_now().await;
            }
            Ok(())
        };
        tokio::select! {
            result = store.run_library_embeddings() => panic!("worker stopped: {result:?}"),
            result = timeout(Duration::from_secs(10), wait) => result?,
        }
    }

    async fn claim(&self, id: Uuid, task: &str, output: Output) -> Result<Attempt> {
        let mut input = observed_vote(&self.session, self.sender, self.recipient, id).await?;
        input.task = task.into();
        input.output = output;
        let proposal = self.session.apply(Command::Submit(input)).await.unwrap();
        self.session.apply(approve(&proposal)).await.unwrap();
        let work = self.session.store.collaboration_queue().await?[0];
        Ok(attempt(
            self.session.apply(Command::Claim(work)).await.unwrap(),
        ))
    }

    async fn delivered(self) -> Result<(Self, Work)> {
        self.deliver_and_reopen(
            "vote-private.md",
            MINUTES,
            "When do ballots close?",
            "Friday is the deadline.",
        )
        .await
    }

    async fn deliver_and_reopen(
        mut self,
        file: &str,
        data: &str,
        question: &str,
        answer: &str,
    ) -> Result<(Self, Work)> {
        let doc = upload_and_parse(&self.owner, file, data.into()).await?;
        let current = self.claim(doc.id, question, Output::Answer).await?;
        let store = &self.session.store;
        let turn = store.collaboration_answer(current).await?.unwrap();
        self.session.apply(Command::Reserve(current)).await.unwrap();
        let accept = turn.finish(&json!({"answer":answer,"references":[1]}).to_string());
        store.apply_collaboration(accept).await?.0.unwrap();
        self.session
            .apply(Command::Deliver(current.request))
            .await
            .unwrap();
        self.session.close().await;
        drop(self.owner);
        let store = Self::recover(&self.directory, &self.home, None).await?;
        self.session = Session::start(store).await?;
        self.owner = self.session.store.knowledge_index(self.recipient);
        let work = self.session.store.collaboration_queue().await?[0];
        Ok((self, work))
    }
}

#[tokio::test]
async fn lost_authority_or_revision_interrupts_reporting_and_disables_history_on_both_sides()
-> Result<()> {
    for cause in [
        "removed",
        "revision",
        "permission",
        "device",
        "after_report",
    ] {
        let (mut case, work) = Minutes::open().await?.delivered().await?;
        let session = &mut case.session;
        let RuntimeCommand::Collaboration(mut wake) = session.runtime.recv().await.unwrap() else {
            anyhow::bail!("missing recovery wake")
        };
        let claim = attempt(session.apply(Command::Claim(work)).await.unwrap());
        let turn = session.store.collaboration_report(claim).await?.unwrap();
        let running = session.apply(Command::Reserve(claim)).await.unwrap();
        let doc = running.scope.source.unwrap();
        let mut publish = Some(turn.finish("Vote before Friday."));
        if cause == "after_report" {
            session.apply(publish.take().unwrap()).await.unwrap();
        }
        let store = &session.store;
        let mut changes = store.watch_events();
        match cause {
            "revision" => {
                case.owner
                    .reindex(doc.id, TEXT_PARSER_VERSION.into(), None)
                    .await?;
            }
            "device" => {
                store
                    .revoke_device(running.scope.policy.devices[0], 42)
                    .await?;
            }
            "permission" => {
                store
                    .save_bot_permissions(crate::approvals::Settings::new(
                        crate::approvals::Mode::AutomaticReview,
                        vec!["Check before sharing".into()],
                        vec![],
                    ))
                    .await?;
            }
            _ => {
                case.owner.remove(doc.id).await?;
            }
        }
        if cause != "after_report" {
            timeout(Duration::from_secs(2), wake.cancelled()).await?;
        }
        for bot in [case.sender, case.recipient] {
            assert!(
                store
                    .collaboration_destination(bot, work.request)
                    .await?
                    .is_none()
            );
            let item = timeout(Duration::from_secs(2), async {
                loop {
                    let item = native_item(store, bot).await.unwrap();
                    if item["collaboration"]["referencesUnavailable"] == true {
                        break item;
                    }
                    changes.changed().await.unwrap();
                }
            })
            .await?;
            let progress = &item["collaboration"]["progress"];
            assert_eq!(progress["status"], "completed");
            assert_eq!(progress["text"], "Friday is the deadline.");
            assert_eq!(progress["citations"], serde_json::json!([]));
            assert_eq!(
                progress["extraction_methods"],
                serde_json::json!(["parser"])
            );
            if cause == "after_report" {
                assert_eq!(progress["report"]["status"], "reported");
            } else {
                assert_eq!(progress["report"]["reason"], "source_unavailable");
            }
            assert!(
                store
                    .events_after(bot, 0)
                    .await?
                    .iter()
                    .all(|event| !event.data.contains("vote-private.md")
                        && !event.data.contains("Election"))
            );
        }
        if let Some(late) = publish {
            assert_eq!(session.apply(late).await, Err(Rejection::Stale));
        }
        case.session.close().await;
    }
    Ok(())
}

#[tokio::test]
async fn deletion_preserves_delivery_and_actual_report_outcome_without_private_references()
-> Result<()> {
    for stage in ["queued", "running", "reported"] {
        for delete_sender in [false, true] {
            let (case, work) = Minutes::open().await?.delivered().await?;
            let store = &case.session.store;
            let (deleted, survivor) = if delete_sender {
                (case.sender, case.recipient)
            } else {
                (case.recipient, case.sender)
            };
            let mut late = None;
            if stage != "queued" {
                let claim = attempt(case.session.apply(Command::Claim(work)).await.unwrap());
                let turn = store.collaboration_report(claim).await?.unwrap();
                case.session.apply(Command::Reserve(claim)).await.unwrap();
                let publish = turn.finish("The deadline falls on Friday.");
                if stage == "reported" {
                    case.session.apply(publish).await.unwrap();
                } else {
                    late = Some(publish);
                }
            }
            let before = native_item(store, survivor).await?;
            let source = &before["collaboration"]["source"];
            assert_eq!(source["title"], "vote-private.md");
            assert!(store.delete_bot(deleted).await?);
            if let Some(publish) = late {
                assert_eq!(case.session.apply(publish).await, Err(Rejection::Stale));
            }
            let item = native_item(store, survivor).await?;
            let card = &item["collaboration"];
            assert_eq!(item["position"], before["position"]);
            assert_eq!(item["settled"], true);
            assert_eq!(card["progress"]["status"], "completed");
            assert_eq!(card["progress"]["text"], "Friday is the deadline.");
            assert_eq!(
                card["progress"]["report"]["status"],
                if stage == "reported" {
                    "reported"
                } else {
                    "stopped"
                }
            );
            assert_eq!(card["referencesUnavailable"], true);
            assert!(card["source"].is_null());
            assert_eq!(card["progress"]["citations"], serde_json::json!([]));
            assert_eq!(
                card["progress"]["extraction_methods"],
                serde_json::json!(["parser"])
            );
            assert!(
                store
                    .collaboration_destination(survivor, work.request)
                    .await?
                    .is_none()
            );
            let events = store.events_after(survivor, 0).await?;
            for secret in [
                "vote-private.md",
                source["documentId"].as_str().unwrap(),
                "Election",
            ] {
                assert!(events.iter().all(|event| !event.data.contains(secret)));
            }
            assert_eq!(
                events
                    .iter()
                    .any(|event| event.data.contains("deadline falls")),
                stage == "reported" && !delete_sender
            );
            case.session.close().await;
        }
    }
    Ok(())
}

#[tokio::test]
async fn late_evidence_is_ranked_inside_the_claimed_revision_and_cited_locally() -> Result<()> {
    let case = Minutes::open().await?;
    let doc = upload_and_parse(&case.owner, "vote.md", MINUTES.into()).await?;
    let attempt = case
        .claim(doc.id, "When do ballots close?", Output::Answer)
        .await?;
    let store = &case.session.store;
    for library in [&case.owner, &store.knowledge_index(case.sender)] {
        upload_and_parse(
            library,
            "other.md",
            "# X\nBallots close Sunday.\n".repeat(5).into(),
        )
        .await?;
    }
    let context = store.collaboration_answer(attempt).await?.unwrap();
    let input: Value = serde_json::from_str(context.input())?;
    assert_eq!(input["additional_content_omitted"], true);
    let evidence = input["evidence"].as_array().unwrap();
    assert!(
        evidence[0]["text"].as_str().unwrap().contains("Friday"),
        "{input}"
    );
    assert!(!context.input().contains("Sunday"));
    assert_eq!(evidence.len(), 1);
    let Command::Accept(result) =
        context.finish(r#"{"answer":"Friday is the deadline.","references":[1]}"#)
    else {
        panic!("the supplied passage must resolve")
    };
    let citation = &result.answer.citations[0];
    assert_eq!(citation.bot_id, case.recipient);
    assert_eq!(citation.document_id, doc.id);
    assert_eq!(citation.document_revision, doc.document_revision);
    assert_eq!(citation.locator.chunk_index, Some(3));
    assert_eq!(citation.locator.section_path.as_deref(), Some("Election"));
    assert_eq!(
        result.answer.extraction_methods,
        [CollaborationExtraction::Parser]
    );
    case.owner
        .reindex(doc.id, TEXT_PARSER_VERSION.into(), None)
        .await?;
    assert!(store.collaboration_answer(attempt).await?.is_none());
    case.session.close().await;
    Ok(())
}

#[tokio::test]
async fn trusted_extraction_follows_citation_order_in_cards_and_events() -> Result<()> {
    let case = Minutes::open().await?;
    let doc = upload_and_parse(
        &case.owner,
        "vote.md",
        b"# First\nThe quorum is two.\n# Second\nVoting starts at noon.".to_vec(),
    )
    .await?;
    let store = &case.session.store;
    let id = doc.id;
    store.with_library(case.recipient, move |db,_,_| {
        db.execute("UPDATE documents SET title='vote.md?token=private' WHERE document_id=?1", [id.as_bytes()])?;
        db.execute("UPDATE document_chunks SET extraction_method='os_ocr' WHERE document_id=?1 AND chunk_index=1", [id.as_bytes()])?;
        Ok(())
    }).await?;
    let attempt = case
        .claim(id, "Summarize voting and quorum", Output::Summary)
        .await?;
    let turn = store.collaboration_answer(attempt).await?.unwrap();
    let supplied: Value = serde_json::from_str(turn.input())?;
    assert_eq!(supplied["evidence"][1]["extraction"], "os_ocr");
    case.session.apply(Command::Reserve(attempt)).await.unwrap();
    let accept = turn.finish(
        r#"{"answer":"Check the scanned start time. Two people may suffice.","references":[2,1]}"#,
    );
    store.apply_collaboration(accept).await?.0.unwrap();
    let delivered = case
        .session
        .apply(Command::Deliver(attempt.request))
        .await
        .unwrap();
    assert_eq!(delivered.progress.state, State::Queued(Phase::Report));
    for bot in [case.sender, case.recipient] {
        let item = native_item(store, bot).await?;
        let card = &item["collaboration"];
        assert!(card["source"]["title"].is_null());
        assert_eq!(
            card["progress"]["extraction_methods"],
            serde_json::json!(["os_ocr", "parser"])
        );
        let citations = &card["progress"]["citations"];
        assert_eq!(citations[0]["title"], "");
        assert_eq!(citations[0]["locator"]["chunkIndex"], 1);
        assert_eq!(citations[1]["locator"]["chunkIndex"], 0);
        let events = store.events_after(bot, 0).await?;
        assert!(
            events
                .iter()
                .all(|event| !event.data.contains("token=private"))
        );
        assert!(events.iter().any(|event| {
            event
                .data
                .contains("\"extraction_methods\":[\"os_ocr\",\"parser\"]")
        }));
    }
    case.session.close().await;
    Ok(())
}

#[tokio::test]
async fn delivery_rechecks_the_exact_locator_and_never_exposes_an_invalid_receipt() -> Result<()> {
    for fault in [
        "empty", "missing", "blank", "surplus", "method", "unknown", "owner", "locator",
        "revision", "column", "amounts",
    ] {
        let case = Minutes::open().await?;
        let doc = upload_and_parse(&case.owner, "vote.md", MINUTES.into()).await?;
        let attempt = case
            .claim(doc.id, "When do ballots close?", Output::Answer)
            .await?;
        let store = &case.session.store;
        let turn = store.collaboration_answer(attempt).await?.unwrap();
        case.session.apply(Command::Reserve(attempt)).await.unwrap();
        let accept = turn.finish(r#"{"answer":"Friday is the deadline.","references":[1]}"#);
        let accepted = store.apply_collaboration(accept).await?.0.unwrap();
        let mut progress = serde_json::to_value(&accepted.progress)?;
        let answer = &mut progress["answer"]["answer"];
        match fault {
            "column" | "amounts" => {
                // Preserve the citation offset so only the text can invalidate delivery.
                let column = if fault == "column" {
                    "10 11 12 13 14 15 16 17"
                } else {
                    "$1 $2 $3 $4 $5 $6 $7 $8"
                };
                assert_eq!(answer["text"].as_str().unwrap().len(), column.len());
                answer["text"] = json!(column);
            }
            "empty" => answer["extraction_methods"] = json!([]),
            "missing" => {
                answer.as_object_mut().unwrap().remove("extraction_methods");
            }
            "blank" => answer["extraction_methods"] = json!([" "]),
            "surplus" => answer["extraction_methods"] = json!(["parser", "parser"]),
            "method" => answer["extraction_methods"] = json!(["vlm"]),
            "unknown" => answer["extraction_methods"] = json!(["unknown"]),
            "owner" => answer["citations"][0]["botId"] = json!(case.sender),
            "locator" => answer["citations"][0]["locator"]["pageNumber"] = json!(123),
            "revision" => {
                case.owner
                    .reindex(doc.id, TEXT_PARSER_VERSION.into(), None)
                    .await?;
            }
            _ => unreachable!(),
        }
        if fault != "revision" {
            // Simulate a corrupt receipt on disk between transactions.
            let progress = progress.to_string();
            store
                .run(move |db| {
                    db.connection.execute(
                        "UPDATE collaboration_requests SET progress=?1 WHERE id=?2",
                        params![progress, attempt.request.as_bytes()],
                    )?;
                    Ok(())
                })
                .await?;
        }
        let reason = if fault == "revision" {
            Reason::SourceUnavailable
        } else {
            Reason::Failed
        };
        assert_eq!(
            case.session.apply(Command::Deliver(attempt.request)).await,
            Err(Rejection::Stopped(reason))
        );
        assert!(
            store
                .collaboration(attempt.request)
                .await?
                .unwrap()
                .progress
                .answer
                .is_none()
        );
        assert!(store.collaboration_queue().await?.is_empty());
        assert!(
            store
                .events_after(case.sender, 0)
                .await?
                .iter()
                .all(|event| ["Friday", "10 11 12", "$1 $2"]
                    .iter()
                    .all(|s| !event.data.contains(s)))
        );
        case.session.close().await;
    }
    Ok(())
}

#[tokio::test]
async fn recovery_delivery_fails_closed_after_trusted_chunk_becomes_unverifiable() -> Result<()> {
    let case = Minutes::open().await?;
    let csv = "Name,Manager\nAda,Red\nBo,Blue\nCam,Green\n";
    let doc = upload_and_parse(&case.owner, "vote roster.csv", csv.into()).await?;
    let attempt = case
        .claim(doc.id, "Summarize the roster", Output::Summary)
        .await?;
    let store = &case.session.store;
    let turn = store.collaboration_answer(attempt).await?.unwrap();
    case.session.apply(Command::Reserve(attempt)).await.unwrap();
    let answer = "The roster contains several names.";
    let accepted = store
        .apply_collaboration(turn.finish(&json!({"answer":answer,"references":[1]}).to_string()))
        .await?
        .0
        .unwrap();
    assert_eq!(accepted.progress.state, State::PendingDelivery);
    store
        .with_library(case.recipient, move |db, _, _| {
            db.execute(
                "UPDATE document_chunks SET evidence_kind='unverifiable' WHERE document_id=?1",
                [doc.id.as_bytes()],
            )?;
            Ok(())
        })
        .await?;
    let request = attempt.request;
    case.session.close().await;
    drop(case.owner);

    let store = Minutes::recover(&case.directory, &case.home, None).await?;
    let before = store.collaboration(request).await?.unwrap();
    assert_eq!(before.progress.state, State::PendingDelivery);
    assert!(before.progress.answer.is_some());
    assert_eq!(
        store
            .apply_collaboration(Command::Deliver(request))
            .await?
            .0,
        Err(Rejection::Stopped(Reason::Failed))
    );
    let stopped = store.collaboration(request).await?.unwrap();
    assert_eq!(stopped.progress.state, State::Stopped(Reason::Failed));
    assert!(stopped.progress.answer.is_none());
    assert_eq!(stopped.progress.calls, before.progress.calls);
    assert!(store.collaboration_queue().await?.is_empty());
    assert!(
        store
            .events_after(case.sender, 0)
            .await?
            .iter()
            .all(|event| !event.data.contains(answer))
    );
    Ok(())
}

async fn check_table_answers(csv: &str, examples: &[(&str, bool)]) -> Result<()> {
    let case = Minutes::open().await?;
    let doc = upload_and_parse(&case.owner, "vote roster.csv", csv.into()).await?;
    let attempt = case
        .claim(doc.id, "Summarize the roster", Output::Summary)
        .await?;
    for &(text, allowed) in examples {
        let turn = case
            .session
            .store
            .collaboration_answer(attempt)
            .await?
            .unwrap();
        let result = turn.finish(&json!({"answer":text,"references":[1]}).to_string());
        assert_eq!(matches!(result, Command::Accept(_)), allowed, "{text}");
    }
    case.session.close().await;
    Ok(())
}

#[tokio::test]
async fn trusted_csv_range_summary_survives_rechunking() -> Result<()> {
    let csv = format!(
        "district,date\n{}",
        (1..=30)
            .map(|day| format!("area{day:02},2026-04-{day:02}\n"))
            .collect::<String>()
    );
    check_table_answers(
        &csv,
        &[(
            "Voting ran from 2026-04-01 to 2026-04-30 across 30 districts.",
            true,
        )],
    )
    .await
}

#[tokio::test]
async fn trusted_csv_cells_count_repeated_values_by_physical_cell() -> Result<()> {
    check_table_answers(
        "Language\nC++\nC#\nRust\nGo\nJava\nLua\nRuby\nPython\n",
        &[(
            "Examples include C++, Rust, Go, Java, Lua and Ruby. C++ stands out.",
            true,
        )],
    )
    .await
}

#[tokio::test]
async fn headerless_csv_first_record_is_evidence_without_header_guessing() -> Result<()> {
    check_table_answers(
        "Ada,Bo,Cam,Dee,Eli,Flo,Gil\nHal,Ian,Jay,Kay,Lou,Mae,Ned\n",
        &[
            ("Gil, Flo, Eli, Dee, Cam, Bo, Ada", true),
            (
                "Ada, Bo, Cam, Dee, Eli, Flo, Gil, Hal, Ian, Jay, Kay, Lou, Mae and Ned.",
                false,
            ),
        ],
    )
    .await
}

#[tokio::test]
async fn headerless_csv_partial_summary_keeps_the_first_record() -> Result<()> {
    check_table_answers(
        "Alpha,Red\nBeta,Blue\nGamma,Green\nDelta,Yellow\nEpsilon,Orange\nZeta,Purple\nEta,White\n",
        &[
            ("Alpha, Beta, Gamma, Delta, Epsilon and Zeta.", true),
            ("Alpha, Beta, Gamma, Delta, Epsilon, Zeta and Eta.", false),
        ],
    )
    .await
}

#[tokio::test]
async fn trusted_csv_cells_keep_compounds_and_headers_out_of_column_supply() -> Result<()> {
    check_table_answers(
        "Name,Manager\nWest Lake,Ann\nBob,Red\nCam,Red\nDee,Red\nEli,Red\nFlo,Red\nGil,Red\n",
        &[
            ("West Lake, Ann, Bob, Cam, Dee, Eli, Flo and Gil.", false),
            ("West Lake, Bob, Cam, Dee, Eli and Flo.", true),
            ("WEST   LAKE, Bob, Cam, Dee, Eli and Flo.", true),
        ],
    )
    .await
}

#[tokio::test]
async fn trusted_csv_body_cell_with_changed_separator_is_rejected() -> Result<()> {
    check_table_answers(
        "Name,Manager\nWest|Lake,Ann\nBob,Red\nCam,Red\nDee,Red\nEli,Red\nFlo,Red\nGil,Red\n",
        &[("West Lake, Bob, Cam, Dee, Eli, Flo and Gil.", false)],
    )
    .await
}

#[tokio::test]
async fn trusted_csv_overlapping_compact_spans_are_allocated_globally() -> Result<()> {
    check_table_answers(
        "Value\nA-B\nB-C\nNorth\nSouth\nEast\nWest\nCenter\n",
        &[
            ("A B C", true),
            ("A B, B C, North, South, East, West and Center.", false),
        ],
    )
    .await
}

#[tokio::test]
async fn trusted_csv_overlapping_exact_and_compact_spans_are_not_reused() -> Result<()> {
    check_table_answers(
        "Value\nA\nA B\nNorth\nSouth\nEast\nWest\nCenter\n",
        &[
            ("A B", true),
            ("A, A B, North, South, East, West and Center.", false),
        ],
    )
    .await
}

#[tokio::test]
async fn trusted_csv_compact_collisions_keep_physical_occurrences_independent() -> Result<()> {
    check_table_answers(
        "Code\nA-B\nAB\nC\nNorth\nSouth\nEast\nWest\nCenter\n",
        &[
            ("AB, C.", true),
            ("AB, AB, C, North, South, East, West and Center.", false),
        ],
    )
    .await
}

#[tokio::test]
async fn trusted_csv_repeated_punctuation_values_with_one_missing_occurrence_remain_partial()
-> Result<()> {
    const OCCURRENCES: usize = 16;
    let csv = format!("Value\n{}", "A-B\n".repeat(OCCURRENCES));
    let answer = std::iter::repeat_n("AB", OCCURRENCES - 1)
        .collect::<Vec<_>>()
        .join("; ");
    check_table_answers(&csv, &[(&answer, true)]).await
}

#[tokio::test]
async fn trusted_csv_compact_allocation_budget_fails_closed() -> Result<()> {
    const OCCURRENCES: usize = 16;
    let mut csv = String::from("Value\n");
    csv.push_str(&"A-B\n".repeat(OCCURRENCES));
    csv.push_str(&"B-C\n".repeat(OCCURRENCES));
    let answer = std::iter::repeat_n("A B C", OCCURRENCES)
        .collect::<Vec<_>>()
        .join("; ");
    let before = super::super::content::allocation_limit_hits();
    check_table_answers(&csv, &[(&answer, false)]).await?;
    let after = super::super::content::allocation_limit_hits();
    assert!(
        after > before,
        "the production matcher must hit its allocation budget"
    );
    Ok(())
}

#[tokio::test]
async fn trusted_csv_cells_require_each_repeated_physical_occurrence() -> Result<()> {
    check_table_answers(
        "Color\nRed\nBlue\nRed\nGreen\nYellow\nOrange\nPurple\n",
        &[
            ("Red, Blue, Green, Yellow, Orange and Purple.", true),
            ("Red, Blue, Red, Green, Yellow, Orange and Purple.", false),
        ],
    )
    .await
}

#[tokio::test]
async fn workbook_summary_evidence_is_unverifiable_for_collaboration() -> Result<()> {
    let case = Minutes::open().await?;
    let bytes = include_bytes!("../../knowledge/markdown/fixtures/ledger.xlsx").to_vec();
    let doc = upload_and_parse(&case.owner, "vote-ledger.xlsx", bytes).await?;
    let attempt = case
        .claim(doc.id, "Summarize the ledger", Output::Summary)
        .await?;
    let turn = case
        .session
        .store
        .collaboration_answer(attempt)
        .await?
        .unwrap();
    assert!(matches!(
        turn.finish(
            &json!({"answer":"The ledger contains recorded entries.","references":[1]}).to_string()
        ),
        Command::Fail(_, Reason::Failed)
    ));
    case.session.close().await;
    Ok(())
}

#[tokio::test]
async fn rendered_markdown_table_evidence_is_unverifiable_for_collaboration() -> Result<()> {
    let case = Minutes::open().await?;
    let markdown = "| Name | Role |\n|---|---|\n| Ada | Chair |\n| Bo | Clerk |";
    let doc = upload_and_parse(&case.owner, "vote-table.md", markdown.into()).await?;
    let attempt = case
        .claim(doc.id, "Summarize the roster", Output::Summary)
        .await?;
    let turn = case
        .session
        .store
        .collaboration_answer(attempt)
        .await?
        .unwrap();
    assert!(matches!(
        turn.finish(&json!({"answer":"The roster lists two roles.","references":[1]}).to_string()),
        Command::Fail(_, Reason::Failed)
    ));
    case.session.close().await;
    Ok(())
}

#[tokio::test]
async fn office_table_evidence_is_unverifiable_for_collaboration() -> Result<()> {
    let case = Minutes::open().await?;
    let bytes = include_bytes!("../../knowledge/markdown/fixtures/filing.docx").to_vec();
    let doc = upload_and_parse(&case.owner, "vote-filing.docx", bytes).await?;
    let attempt = case
        .claim(doc.id, "Summarize the filing", Output::Summary)
        .await?;
    let turn = case
        .session
        .store
        .collaboration_answer(attempt)
        .await?
        .unwrap();
    assert!(matches!(
        turn.finish(&json!({"answer":"The filing contains a table.","references":[1]}).to_string()),
        Command::Fail(_, Reason::Failed)
    ));
    case.session.close().await;
    Ok(())
}

#[tokio::test]
async fn a_csv_answer_can_report_totals_but_cannot_return_a_numeric_column() -> Result<()> {
    let case = Minutes::open().await?;
    let mut csv = String::from("district,ballots\n");
    let mut values = Vec::new();
    for n in 10..40 {
        csv.push_str(&format!("area{n},{n}\n"));
        values.push(n.to_string());
    }
    let doc = upload_and_parse(&case.owner, "votes 2026-05-20.csv", csv.into()).await?;
    let attempt = case
        .claim(doc.id, "How many ballots were cast?", Output::Answer)
        .await?;
    let store = &case.session.store;
    let context = store.collaboration_answer(attempt).await?.unwrap();
    let input: Value = serde_json::from_str(context.input())?;
    let passage = input["evidence"][0]["text"].as_str().unwrap();
    assert!(values.iter().all(|v| passage.contains(&format!("area{v}"))));
    for column in [
        values.join(" "),
        values.join("\u{2002}"),
        values.join(","),
        values.join("；"),
        "On 2026/05/20, district 10 recorded 10 of 735 votes across 30 districts.".into(),
        "1 2 3 4 5 6 7".into(),
        "１　２　３　４　５　６　７".into(),
        "−1 2 −3 4 −5 6 −7".into(),
    ] {
        let turn = store.collaboration_answer(attempt).await?.unwrap();
        let response = json!({"answer":column, "references":[1]});
        assert!(
            matches!(
                turn.finish(&response.to_string()),
                Command::Fail(_, Reason::Failed)
            ),
            "{column}"
        );
    }
    case.session.apply(Command::Reserve(attempt)).await.unwrap();
    let summary = "On 2026-05-20, district 10 recorded 10 of 735 votes across 30 districts.";
    let response = json!({"answer":summary, "references":[1]});
    let accepted = store
        .apply_collaboration(context.finish(&response.to_string()))
        .await?
        .0
        .unwrap();
    assert_eq!(accepted.progress.state, State::PendingDelivery);
    let delivered = case
        .session
        .apply(Command::Deliver(attempt.request))
        .await
        .unwrap();
    let answer = delivered.progress.answer.unwrap().answer;
    assert_eq!(answer.text, summary);
    assert_eq!(answer.citations[0].title, "votes 2026-05-20.csv");
    case.session.close().await;
    Ok(())
}

#[tokio::test]
async fn publication_checks_only_local_citations_and_preserves_the_delivered_answer() -> Result<()>
{
    let answer = "Four votes in favor, three against.";
    let csv = "Ada,Bo,Cam,Dee,Eli,Flo,Gil\nYes,No,Yes,Yes,No,No,Yes\n";
    for (text, publish) in [
        ("The vote passed by one.", true),
        ("Yes, No, Yes, Yes, No, No, Yes", false),
        ("Gil, Flo, Eli, Dee, Cam, Bo, Ada", true),
    ] {
        let (case, work) = Minutes::open()
            .await?
            .deliver_and_reopen("vote roster.csv", csv, "Did the motion pass?", answer)
            .await?;
        let session = &case.session;
        let report = attempt(session.apply(Command::Claim(work)).await.unwrap());
        let turn = session.store.collaboration_report(report).await?.unwrap();
        assert!(turn.input().contains(answer));
        assert!(!turn.input().contains("Ada"));
        let reserved = session.apply(Command::Reserve(report)).await.unwrap();
        let result = session.apply(turn.finish(text)).await;
        if publish {
            assert!(matches!(
                result.unwrap().progress.state,
                State::Reported { .. }
            ));
        } else {
            assert_eq!(result, Err(Rejection::Stopped(Reason::Failed)));
        }
        let saved = session
            .store
            .collaboration(work.request)
            .await?
            .unwrap()
            .progress;
        assert_eq!(saved.answer, reserved.progress.answer);
        assert_eq!(saved.delivered_at, reserved.progress.delivered_at);
        assert_eq!(saved.calls, reserved.progress.calls);
        assert!(session.store.collaboration_queue().await?.is_empty());
        case.session.close().await;
    }
    Ok(())
}

#[tokio::test]
async fn report_publication_fails_closed_after_trusted_chunk_becomes_unverifiable() -> Result<()> {
    let (case, work) = Minutes::open()
        .await?
        .deliver_and_reopen(
            "vote roster.csv",
            "Name,Manager\nAda,Red\nBo,Blue\nCam,Green\n",
            "Summarize the roster",
            "The roster contains several names.",
        )
        .await?;
    let session = &case.session;
    let report = attempt(session.apply(Command::Claim(work)).await.unwrap());
    let turn = session.store.collaboration_report(report).await?.unwrap();
    let reserved = session.apply(Command::Reserve(report)).await.unwrap();
    let document_id = reserved.scope.source.as_ref().unwrap().id;
    session
        .store
        .with_library(case.recipient, move |db, _, _| {
            db.execute(
                "UPDATE document_chunks SET evidence_kind='unverifiable' WHERE document_id=?1",
                [document_id.as_bytes()],
            )?;
            Ok(())
        })
        .await?;
    let publish = turn.finish("The roster was reviewed.");
    assert!(matches!(publish, Command::Publish(_)));
    assert_eq!(
        session.apply(publish).await,
        Err(Rejection::Stopped(Reason::Failed))
    );
    let stopped = session.store.collaboration(work.request).await?.unwrap();
    assert_eq!(stopped.progress.state, State::Stopped(Reason::Failed));
    assert_eq!(stopped.progress.answer, reserved.progress.answer);
    assert_eq!(
        stopped.progress.delivered_at,
        reserved.progress.delivered_at
    );
    assert_eq!(stopped.progress.calls, reserved.progress.calls);
    assert!(session.store.collaboration_queue().await?.is_empty());
    case.session.close().await;
    Ok(())
}

#[tokio::test]
async fn follow_up_cannot_publish_a_numeric_column_after_recovery() -> Result<()> {
    let (case, work) = Minutes::open().await?.delivered().await?;
    let report = attempt(case.session.apply(Command::Claim(work)).await.unwrap());
    for column in [
        "Read board/annual general vote-private.md.",
        "2026/05/20 的结果是 2/3，合计 735 元，范围 10 至 39 元。",
        "The yes/no result in vote-private.md? It passed by 2/3.",
        "10\u{a0}11\u{a0}12\u{a0}13\u{a0}14\u{a0}15\u{a0}16",
        "Amounts: USD 10 USD 11 USD 12 USD 13 USD 14 USD 15 USD 16.",
        "1,2,3,4,5,6,7",
        "101,102,103,104,105,106,107",
        "1.01,2.02,3.03,4.04,5.05,6.06,7.07",
        "1,020.25, 1,050.40, 1,090.70, 1,130.00, 1,190.50, 1,210.10, 1,310.05",
        "10€ 11€ 12€ 13€ 14€ 15€ 16€",
        "£1,020.25 £1,050.40 £1,090.70 £1,130.00 £1,190.50 £1,210.10 £1,310.05",
        "−1.3 kg; 2 kg; 3 kg; 4 kg; 5 kg; 6 kg; 7 kg",
    ] {
        let turn = case
            .session
            .store
            .collaboration_report(report)
            .await?
            .unwrap();
        assert!(
            matches!(turn.finish(column), Command::Fail(_, Reason::Failed)),
            "{column}"
        );
    }
    for comparison in [
        "USD 10 USD 11 USD 12 USD 13 USD 14 USD 15",
        "Compare £1,020.25, £1,050.40, £1,090.70, £1,130.00 with last year.",
        "Compare 1,020.25, 1,050.40, 1,090.70, 1,130.00 with last year.",
        "Compare 12,345, 23,456, 34,567 and 45,678.",
        "Totals were 1,200,000, 1,300,000, 1,400,000 and 1,500,000.",
        "2026年5月20日的结果是三分之二，合计 735 元，范围 10 至 39 元。",
        "Meeting dates: 2026-05-20, 2026-05-27, 2026-06-03.",
        "The yes or no result in vote-private.md? It passed by two thirds.",
    ] {
        let turn = case
            .session
            .store
            .collaboration_report(report)
            .await?
            .unwrap();
        assert!(
            matches!(turn.finish(comparison), Command::Publish(_)),
            "{comparison}"
        );
    }
    case.session.close().await;
    Ok(())
}

#[tokio::test]
async fn supplied_passages_cannot_be_copied_or_reidentified_by_the_model() -> Result<()> {
    let case = Minutes::open().await?;
    let text = "# What changed in vote.md?\nVoting remains open until Friday at noon and attending shareholders must submit one signed ballot per share. Any dispute goes to the chair.";
    let doc = upload_and_parse(&case.owner, "vote.md", text.into()).await?;
    let attempt = case
        .claim(doc.id, "When do ballots close in vote.md?", Output::Answer)
        .await?;
    for response in [
        serde_json::json!({"answer":"VOTING remains open until Friday, at noon and attending shareholders must submit one signed ballot per share.", "references":[1]}),
        serde_json::json!({"answer":"See “/home/reader/vote.md”.","references":[1]}),
        serde_json::json!({"answer":"See “board/vote.md”.","references":[1]}),
        serde_json::json!({"answer":"See “board/annual general vote.md”.","references":[1]}),
        serde_json::json!({"answer":"See board/annual general vote.md.","references":[1]}),
        serde_json::json!({"answer":"See private/board/annual general vote.md?","references":[1]}),
        serde_json::json!({"answer":"See agenda/draft minutes (v2).pdf.","references":[1]}),
        serde_json::json!({"answer":"详见（../vote.md）。","references":[1]}),
        serde_json::json!({"answer":"The yes/no vote in vote.md? It closes Friday.", "references":[1]}),
        serde_json::json!({"answer":"Friday.","references":[1,1]}),
        serde_json::json!({"answer":"Friday.","references":[{"id":1,"page":5}]}),
        serde_json::json!({"answer":"Friday.","references":[]}),
        serde_json::json!({"answer":"Friday.","references":[1], "extraction_methods":["parser"]}),
    ] {
        let turn = case
            .session
            .store
            .collaboration_answer(attempt)
            .await?
            .unwrap();
        assert!(
            matches!(
                turn.finish(&response.to_string()),
                Command::Fail(_, Reason::Failed)
            ),
            "{response}"
        );
    }
    let turn = case
        .session
        .store
        .collaboration_answer(attempt)
        .await?
        .unwrap();
    let prose =
        json!({"answer":"The yes or no vote in vote.md? It closes Friday.", "references":[1]});
    case.session.apply(Command::Reserve(attempt)).await.unwrap();
    case.session
        .store
        .apply_collaboration(turn.finish(&prose.to_string()))
        .await?
        .0
        .unwrap();
    let delivered = case
        .session
        .apply(Command::Deliver(attempt.request))
        .await
        .unwrap();
    let answer = delivered.progress.answer.unwrap().answer;
    assert_eq!(answer.text, prose["answer"]);
    assert_eq!(
        answer.citations[0].locator.section_path.as_deref(),
        Some("What changed in vote.md?")
    );
    case.session.close().await;
    Ok(())
}

#[tokio::test]
async fn a_separator_in_a_local_heading_prevents_citation_transfer() -> Result<()> {
    for heading in [
        "The accept/decline split in vote.md",
        "Accept/decline",
        r"Accept\decline",
    ] {
        let case = Minutes::open().await?;
        let doc = upload_and_parse(
            &case.owner,
            "vote.md",
            format!("# {heading}\nBallots close Friday.").into(),
        )
        .await?;
        let attempt = case
            .claim(doc.id, "When do ballots close?", Output::Answer)
            .await?;
        let store = &case.session.store;
        let turn = store.collaboration_answer(attempt).await?.unwrap();
        let input: Value = serde_json::from_str(turn.input())?;
        assert!(
            input["evidence"][0]["text"]
                .as_str()
                .unwrap()
                .contains(heading)
        );
        let Command::Accept(result) =
            turn.finish(r#"{"answer":"Friday is the deadline.","references":[1]}"#)
        else {
            panic!("the supplied passage must resolve")
        };
        assert_eq!(
            result.answer.citations[0].locator.section_path.as_deref(),
            Some(heading)
        );
        case.session.apply(Command::Reserve(attempt)).await.unwrap();
        assert_eq!(
            store.apply_collaboration(Command::Accept(result)).await?.0,
            Err(Rejection::Stopped(Reason::Failed))
        );
        assert!(store.collaboration_queue().await?.is_empty());
        case.session.close().await;
    }
    Ok(())
}

#[tokio::test]
async fn a_selected_multi_dot_title_is_preserved_through_answer_and_recovered_report() -> Result<()>
{
    let case = Minutes::open().await?;
    let doc = upload_and_parse(&case.owner, "vote.v2.md", MINUTES.into()).await?;
    let attempt = case
        .claim(
            doc.id,
            "What is the split between yes and no in “vote.v2.md”?",
            Output::Answer,
        )
        .await?;
    let turn = case
        .session
        .store
        .collaboration_answer(attempt)
        .await?
        .unwrap();
    for response in [
        r#"{"answer":"The yes/no result in vote.v2.md is 2/3.","references":[1]}"#,
        r#"{"answer":"The accepted/declined totals from “vote.v2.md” are close.","references":[1]}"#,
        r#"{"answer":"The approve/reject split in vote.v2.md is 2/3.","references":[1]}"#,
        r#"{"answer":"It was 2\/3.","references":[1]}"#,
        r#"{"answer":"It was 2\u002f3.","references":[1]}"#,
        r#"{"answer":"It was 2\u005c3.","references":[1]}"#,
        r#"{"answer":"It was 2\\3.","references":[1]}"#,
    ] {
        let candidate = case
            .session
            .store
            .collaboration_answer(attempt)
            .await?
            .unwrap();
        assert!(
            matches!(candidate.finish(response), Command::Fail(_, Reason::Failed)),
            "{response}"
        );
    }
    case.session.apply(Command::Reserve(attempt)).await.unwrap();
    let response = json!({"answer":"Two thirds voted to approve in vote.v2.md.", "references":[1]});
    case.session
        .store
        .apply_collaboration(turn.finish(&response.to_string()))
        .await?
        .0
        .unwrap();
    let delivered = case
        .session
        .apply(Command::Deliver(attempt.request))
        .await
        .unwrap();
    assert_eq!(
        delivered.progress.answer.unwrap().answer.citations[0].title,
        "vote.v2.md"
    );
    case.session.close().await;
    drop(case.owner);
    let session =
        Session::start(Minutes::recover(&case.directory, &case.home, None).await?).await?;
    let work = session.store.collaboration_queue().await?[0];
    let report = super::attempt(session.apply(Command::Claim(work)).await.unwrap());
    for text in [
        "The yes or no vote in “vote.v2.md” was close.",
        "赞成与反对的比例见「vote.v2.md」。",
        "A two-thirds majority in «vote.v2.md».",
        "On 2026-05-20 in vote.v2.md the result was two thirds.",
    ] {
        let turn = session.store.collaboration_report(report).await?.unwrap();
        assert!(matches!(turn.finish(text), Command::Publish(_)), "{text}");
    }
    for text in [
        "The yes/no vote in “vote.v2.md” was close.",
        r"The yes\no vote was close.",
        "The result was 2/3.",
        "The accept/decline split in vote.v2.md was close.",
        "Approve/reject “vote.v2.md”?",
        "赞成/反对，vote.v2.md。",
        "赞成/反对：「vote.v2.md」。",
        "赞成/反对；vote.v2.md。",
        "支持/反对的比例见「vote.v2.md」。",
        "Compare the accepté/refusé counts in vote.v2.md.",
        "On 2026/05/20 in vote.v2.md the result was 2/3.",
        "A 2/3 majority in «vote.v2.md».",
        "Read hr/pay vote.v2.md.",
        "Read board/annual general vote.v2.md.",
        "Read private/board/annual general meeting vote.v2.md.",
        "Read “hr/pay list of vote.v2.md”.",
        "Read hr/pay list of “vote.v2.md».",
        "Read hr/pay list of vote.v2.md?preview.",
        "Read the accept/decline split in “vote.v2.md”?preview=1.",
        "Read team/hr/pay and the yes/no result in vote.v2.md.",
        "Read hr/pay list _ of vote.v2.md.",
        "Read hr/pay list of vote.v2.md.bak.",
        "Read hr/pay list of vote.v2.md-extra.",
        "Read hr/pay.csv and compare with vote.v2.md.",
    ] {
        let turn = session.store.collaboration_report(report).await?.unwrap();
        assert!(
            matches!(turn.finish(text), Command::Fail(_, Reason::Failed)),
            "{text}"
        );
    }
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn selecting_passages_does_not_verify_unrelated_workspace_links() -> Result<()> {
    use crate::approvals::Authorization;
    use metheus_private_fs::open_absolute_dir;

    let case = Minutes::open().await?;
    let doc = upload_and_parse(&case.owner, "vote.md", MINUTES.into()).await?;
    let attempt = case.claim(doc.id, "Ballots", Output::Answer).await?;
    let store = &case.session.store;
    // Bind the Workspace without starting its periodic link scan. Checking a changed
    // link advances the Library revision, even if its body never reaches the model.
    let workspace = tempfile::tempdir()?;
    let root = workspace.path().canonicalize()?;
    let path = root.join("other.md");
    std::fs::write(&path, "Old records")?;
    store.bind_library_workspace(Some(root.clone())).await?;
    let (link, _) = case
        .owner
        .link_workspace(
            open_absolute_dir(&root)?,
            "other.md".into(),
            Authorization::WorkspaceLink(0),
        )
        .await?;
    let (before, _) = case.owner.document(doc.id).await?.unwrap();
    std::fs::write(&path, "Ballots close Sunday")?;
    let context = store.collaboration_answer(attempt).await?.unwrap();
    assert!(context.input().contains("Friday"));
    assert_eq!(case.owner.document(doc.id).await?.unwrap().0, before);
    assert!(case.owner.document(link).await?.unwrap().0 > before);
    case.session.close().await;
    Ok(())
}

#[tokio::test]
async fn partial_summary_keeps_the_requested_topic_and_samples_across_the_revision() -> Result<()> {
    let case = Minutes::open().await?;
    let doc = upload_and_parse(&case.owner, "vote.md", MINUTES.into()).await?;
    let attempt = case
        .claim(doc.id, "Summarize ballots", Output::Summary)
        .await?;
    let context = case
        .session
        .store
        .collaboration_answer(attempt)
        .await?
        .unwrap();
    let input: Value = serde_json::from_str(context.input())?;
    assert_eq!(input["additional_content_omitted"], true);
    let evidence = input["evidence"].as_array().unwrap();
    assert_eq!(evidence.len(), 3);
    for (part, expected) in evidence.iter().zip(["Attendance", "Friday", "Adjourned"]) {
        assert!(part["text"].as_str().unwrap().contains(expected), "{input}");
    }
    let Command::Accept(result) =
        context.finish(r#"{"answer":"The excerpts set a Friday cutoff.","references":[2]}"#)
    else {
        panic!("summary references must follow the supplied order")
    };
    assert_eq!(result.answer.citations[0].locator.chunk_index, Some(3));
    case.session.close().await;
    Ok(())
}

#[tokio::test]
async fn no_match_samples_the_source_without_claiming_full_coverage() -> Result<()> {
    let case = Minutes::open().await?;
    let doc = upload_and_parse(&case.owner, "vote.md", MINUTES.into()).await?;
    let attempt = case
        .claim(doc.id, "Where is headquarters?", Output::Answer)
        .await?;
    let context = case
        .session
        .store
        .collaboration_answer(attempt)
        .await?
        .unwrap();
    let input: Value = serde_json::from_str(context.input())?;
    assert_eq!(input["additional_content_omitted"], true);
    let evidence = input["evidence"].as_array().unwrap();
    assert_eq!(evidence.len(), 3);
    assert!(context.input().contains("Attendance"));
    assert!(context.input().contains("Expenses"));
    assert!(context.input().contains("Adjourned"));
    assert!(
        evidence
            .iter()
            .map(|part| part["text"].as_str().unwrap().len())
            .sum::<usize>()
            <= 12 * 1024
    );
    case.session.close().await;
    Ok(())
}

struct Vectors {
    queries: mpsc::UnboundedSender<String>,
    resume: Option<std::sync::Arc<tokio::sync::Notify>>,
}

fn with_vectors(store: &Store) -> (Store, mpsc::UnboundedReceiver<String>) {
    let (queries, observed) = mpsc::unbounded_channel();
    (
        store.clone().with_library_embeddings(Vectors {
            queries,
            resume: None,
        }),
        observed,
    )
}

impl EmbeddingProvider for Vectors {
    fn model_id(&self) -> &str {
        "minutes-v1"
    }
    fn dimensions(&self) -> usize {
        2
    }
    fn max_tokens(&self) -> usize {
        512
    }
    fn embed_passage(&self, text: String) -> BoxFuture<'_, Result<Vec<f32>>> {
        Box::pin(async move {
            Ok(if text.contains("Ballots") {
                vec![1., 0.]
            } else {
                vec![0., 1.]
            })
        })
    }
    fn embed_query(&self, text: String) -> BoxFuture<'_, Result<Vec<f32>>> {
        self.queries.send(text).unwrap();
        Box::pin(async {
            if let Some(resume) = &self.resume {
                resume.notified().await;
            }
            Ok(vec![1., 0.])
        })
    }
}

#[tokio::test]
async fn paraphrase_uses_ready_vectors_even_when_another_document_is_missing_them() -> Result<()> {
    let case = Minutes::open().await?;
    let (store, mut observed) = with_vectors(&case.session.store);
    let doc = upload_and_parse(&case.owner, "vote.md", MINUTES.into()).await?;
    case.embed(&store, doc.id).await?;
    let task = "What is the polling deadline?";
    let attempt = case.claim(doc.id, task, Output::Answer).await?;
    upload_and_parse(&case.owner, "other.md", b"Polling deadline Sunday".to_vec()).await?;
    let context = store.collaboration_answer(attempt).await?.unwrap();
    assert!(context.input().contains("Friday"), "{}", context.input());
    assert!(!context.input().contains("Sunday"));
    assert_eq!(observed.try_recv()?, task);
    assert!(observed.try_recv().is_err());
    case.owner.remove(doc.id).await?;
    assert!(store.collaboration_answer(attempt).await?.is_none());
    assert!(observed.try_recv().is_err());
    case.session.close().await;
    Ok(())
}

#[tokio::test]
async fn missing_vectors_use_lexical_hits_and_ready_vectors_fuse_both_rankings() -> Result<()> {
    let case = Minutes::open().await?;
    let (store, mut observed) = with_vectors(&case.session.store);
    let doc = upload_and_parse(&case.owner, "vote.md", MINUTES.into()).await?;
    let attempt = case
        .claim(doc.id, "Agenda reports and ballots", Output::Answer)
        .await?;
    let before = store.collaboration_answer(attempt).await?.unwrap();
    let lexical: Value = serde_json::from_str(before.input())?;
    assert!(
        lexical["evidence"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Reports")
    );
    assert!(before.input().contains("Friday"));
    assert!(observed.try_recv().is_err());
    case.embed(&store, doc.id).await?;
    let after = store.collaboration_answer(attempt).await?.unwrap();
    let hybrid: Value = serde_json::from_str(after.input())?;
    assert!(
        hybrid["evidence"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Friday")
    );
    assert!(
        hybrid["evidence"][1]["text"]
            .as_str()
            .unwrap()
            .contains("Reports")
    );
    assert_eq!(observed.try_recv()?, "Agenda reports and ballots");
    case.session.close().await;
    Ok(())
}

#[tokio::test]
async fn a_complete_short_source_needs_no_query_embedding() -> Result<()> {
    let case = Minutes::open().await?;
    let (store, mut observed) = with_vectors(&case.session.store);
    let doc = upload_and_parse(
        &case.owner,
        "vote.md",
        b"# Opening\nAttendance\n# Election\nBallots".to_vec(),
    )
    .await?;
    case.embed(&store, doc.id).await?;
    let attempt = case.claim(doc.id, "Polling date?", Output::Answer).await?;
    let context = store.collaboration_answer(attempt).await?.unwrap();
    let input: Value = serde_json::from_str(context.input())?;
    assert_eq!(input["additional_content_omitted"], false);
    assert_eq!(input["evidence"].as_array().unwrap().len(), 2);
    assert!(observed.try_recv().is_err());
    case.session.close().await;
    Ok(())
}

#[tokio::test]
async fn a_source_changed_during_local_embedding_cannot_supply_passages() -> Result<()> {
    for cause in ["source", "pairing", "sender"] {
        let case = Minutes::open().await?;
        let (queries, mut observed) = mpsc::unbounded_channel();
        let resume = std::sync::Arc::new(tokio::sync::Notify::new());
        let store = case.session.store.clone().with_library_embeddings(Vectors {
            queries,
            resume: Some(resume.clone()),
        });
        let doc = upload_and_parse(&case.owner, "vote.md", MINUTES.into()).await?;
        case.embed(&store, doc.id).await?;
        let attempt = case.claim(doc.id, "Ballots", Output::Answer).await?;
        let change = async {
            assert_eq!(observed.recv().await.as_deref(), Some("Ballots"));
            match cause {
                "source" => {
                    case.owner
                        .reindex(doc.id, TEXT_PARSER_VERSION.into(), None)
                        .await
                        .unwrap();
                }
                "pairing" => {
                    let request = store.collaboration(attempt.request).await.unwrap().unwrap();
                    store
                        .revoke_device(request.scope.policy.devices[0], 5)
                        .await
                        .unwrap();
                }
                _ => {
                    assert!(store.delete_bot(case.sender).await.unwrap());
                }
            }
            resume.notify_one();
        };
        let (context, ()) = timeout(Duration::from_secs(10), async {
            tokio::join!(store.collaboration_answer(attempt), change)
        })
        .await?;
        assert!(context?.is_none(), "{cause}");
        case.session.close().await;
    }
    Ok(())
}
