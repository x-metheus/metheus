use super::*;
use crate::store::knowledge::{
    BotLibrary, EmbeddingProvider, KnowledgeIndex, TEXT_PARSER_VERSION, tests::upload_and_parse,
};
use futures::future::BoxFuture;
use serde_json::Value;
use tokio::time::{Duration, timeout};

const MINUTES: &str = "# Opening\nAttendance\n# Agenda\nReports\n# Accounts\nExpenses\n# Election\nBallots close Friday.\n# Closing\nAdjourned";

struct Minutes {
    session: Session,
    owner: BotLibrary,
    sender: Uuid,
    recipient: Uuid,
    _home: metheus_daemon_instance::LockedDaemonHome,
    _directory: tempfile::TempDir,
}

impl Minutes {
    async fn open() -> Result<Self> {
        let directory = tempfile::tempdir()?;
        let home = metheus_daemon_instance::DaemonHome::at(directory.path())?.lock()?;
        let path = directory.path().join("main.db");
        std::fs::File::create(&path)?;
        let session = Session::open(&path).await?;
        session.store.recover_library_deletions(&home).await?;
        let sender = session.store.create_bot("Sender".into()).await?.id;
        let recipient = session.store.create_bot("Reader".into()).await?.id;
        Ok(Self {
            owner: session.store.knowledge_index(recipient),
            session,
            sender,
            recipient,
            _home: home,
            _directory: directory,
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
    assert_eq!(result.answer.extraction_methods, ["parser"]);
    case.owner
        .reindex(doc.id, TEXT_PARSER_VERSION.into(), None)
        .await?;
    assert!(store.collaboration_answer(attempt).await?.is_none());
    case.session.close().await;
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
        case.owner
            .reindex(doc.id, TEXT_PARSER_VERSION.into(), None)
            .await
            .unwrap();
        resume.notify_one();
    };
    let (context, ()) = timeout(Duration::from_secs(10), async {
        tokio::join!(store.collaboration_answer(attempt), change)
    })
    .await?;
    assert!(context?.is_none());
    case.session.close().await;
    Ok(())
}
