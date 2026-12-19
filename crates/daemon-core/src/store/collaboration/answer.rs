//! A claimed Answer can read one exact revision. Preserve the binding from
//! each supplied passage to its local citation until the response is accepted.
use super::content::{concise, copied};
use super::*;
use crate::settings::ModelAdmissionSnapshot;
use metheus_protocol::{Object, library::LibraryCitation};
use serde_json::json;

const EVIDENCE_BYTES: usize = 12 * 1024;

pub struct TurnContext {
    attempt: Attempt,
    model: ModelAdmissionSnapshot,
    duties: String,
    input: String,
    source_title: Option<String>,
    output: u32,
    passages: Vec<Passage>,
}

struct Passage {
    citation: LibraryCitation,
    method: CollaborationExtraction,
    text: String,
}

// A malformed private receipt is unusable. Let Deliver stop the request just
// as for an absent receipt, instead of indefinitely retrying a decoding error.
// The loader requires a valid receipt for any already delivered answer.
pub(super) fn read_receipt<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<AnswerReceipt>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Stored {
        Valid(AnswerReceipt),
        Unusable(serde::de::IgnoredAny),
    }
    Ok(match Stored::deserialize(deserializer)? {
        Stored::Valid(receipt) => Some(receipt),
        Stored::Unusable(_) => None,
    })
}

/// Check a fresh, unspent claim on the lease that supplies the model input.
fn claimed(
    db: &mut crate::store::Database,
    attempt: Attempt,
    phase: Phase,
) -> Result<Option<Request>> {
    let Some(request) = load(&db.connection, attempt.request)? else {
        return Ok(None);
    };
    if attempt.phase != phase
        || request.progress.state != State::Claimed(attempt)
        || request.progress.reserved(phase)
        || request.progress.wall_time_before_expiry().is_none()
        || invalidated(&db.connection, &mut db.library, &db.settings, &request)?.is_some()
    {
        return Ok(None);
    }
    // Preparing evidence may rehash a link. Reservation will independently
    // check both clocks through the writer before allowing inference.
    Ok(request.progress.wall_time_before_expiry().map(|_| request))
}

impl Store {
    /// Read only the attributed delivery. Never build a chat history or open
    /// the other Bot's document as the sender.
    pub async fn collaboration_report(&self, attempt: Attempt) -> Result<Option<TurnContext>> {
        self.run(move |db| {
            let Some(request) = claimed(db, attempt, Phase::Report)? else {
                return Ok(None);
            };
            let main = &db.connection;
            if request.progress.delivered_at.is_none() {
                return Ok(None);
            }
            let Some(model) = db.settings.admission_snapshot() else {
                return Ok(None);
            };
            let Some(receipt) = request.progress.answer else {
                return Ok(None);
            };
            let duties = main.query_row(
                "SELECT COALESCE(duties, '') FROM bots WHERE id=?1",
                [request.scope.sender.as_bytes()],
                |row| row.get(0),
            )?;
            let input = json!({
                "recipient": request.scope.recipient, "task": request.scope.task,
                "output": request.scope.output, "answer": receipt.answer.text,
                "extraction_methods": receipt.answer.extraction_methods,
            })
            .to_string();
            Ok(Some(TurnContext {
                attempt,
                model,
                duties,
                input,
                source_title: request.progress.source_title,
                output: request.scope.budget.report_tokens,
                passages: Vec::new(),
            }))
        })
        .await
    }

    pub async fn collaboration_answer(&self, attempt: Attempt) -> Result<Option<TurnContext>> {
        let Some((scope, model, duties, source_title)) = self
            .run(move |db| {
                let Some(request) = claimed(db, attempt, Phase::Answer)? else {
                    return Ok(None);
                };
                let main = &db.connection;
                let Some(model) = db.settings.admission_snapshot() else {
                    return Ok(None);
                };
                let duties: String = main.query_row(
                    "SELECT COALESCE(duties, '') FROM bots WHERE id=?1",
                    [request.scope.recipient.as_bytes()],
                    |row| row.get(0),
                )?;
                Ok(Some((
                    request.scope,
                    model,
                    duties,
                    request.progress.source_title,
                )))
            })
            .await?
        else {
            return Ok(None);
        };
        let mut passages = Vec::new();
        let mut evidence = Vec::new();
        let mut more = false;
        if let Some(source) = scope.source {
            let library = self.knowledge_index(scope.recipient);
            let search = library
                .prepare_passages(
                    source.id,
                    source.revision,
                    &scope.task,
                    scope.output == Output::Summary,
                )
                .await?;
            // Embedding may have yielded while either participant, pairing,
            // permissions or the exact Workspace Link changed. Recheck under
            // the lease that actually reads the passages.
            let Some(page) = self
                .run(move |db| {
                    let Some(request) = claimed(db, attempt, Phase::Answer)? else {
                        return Ok(None);
                    };
                    db.library.access(
                        &db.connection,
                        request.scope.recipient,
                        |knowledge, _, _| search(knowledge),
                    )
                })
                .await?
            else {
                return Ok(None);
            };
            more = page.more;
            let mut remaining = EVIDENCE_BYTES;
            for chunk in page.chunks {
                let citation = chunk.citation(scope.recipient, &page.document);
                let method = CollaborationExtraction::from(chunk.extraction_method);
                let mut text = chunk.text;
                if text.len() > remaining {
                    text.truncate(text.floor_char_boundary(remaining));
                    more = true;
                }
                if text.trim().is_empty() {
                    continue;
                }
                remaining -= text.len();
                evidence
                    .push(json!({"id": passages.len() + 1, "text": text, "extraction": method}));
                passages.push(Passage {
                    citation,
                    method,
                    text,
                });
            }
            if passages.is_empty() {
                return Ok(None);
            }
        }
        let input = json!({
            "sender": scope.sender, "task": scope.task, "output": scope.output,
            "evidence": evidence, "additional_content_omitted": more,
        })
        .to_string();
        Ok(Some(TurnContext {
            attempt,
            model,
            duties,
            input,
            source_title,
            output: scope.budget.answer_tokens,
            passages,
        }))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Response {
    answer: String,
    references: Vec<usize>,
}

impl TurnContext {
    pub fn model(&self) -> &ModelAdmissionSnapshot {
        &self.model
    }
    pub fn duties(&self) -> &str {
        &self.duties
    }
    pub fn input(&self) -> &str {
        &self.input
    }
    pub fn output(&self) -> u32 {
        self.output
    }

    /// Reference numbers are local to this attempt. The provider never supplies
    /// titles, locators, ownership, approval decisions or delivery metadata.
    pub fn finish(self, text: &str) -> Command {
        if self.attempt.phase == Phase::Report {
            let text = text.trim();
            if !concise(text, self.source_title.as_deref()) {
                return Command::Fail(self.attempt, Reason::Failed);
            }
            return Command::Publish(ValidatedReport {
                attempt: self.attempt,
                text: text.to_owned(),
            });
        }
        let Some(answer) = self.validate(text) else {
            return Command::Fail(self.attempt, Reason::Failed);
        };
        Command::Accept(ValidatedAnswer {
            attempt: self.attempt,
            answer,
        })
    }

    fn validate(&self, text: &str) -> Option<Answer> {
        let Object(response) = serde_json::from_str::<Object<Response>>(text).ok()?;
        let answer = response.answer.trim();
        if !concise(answer, self.source_title.as_deref())
            || response.references.is_empty() != self.passages.is_empty()
            || copied(answer, self.passages.iter().map(|p| p.text.as_str()))
        {
            return None;
        }
        let mut citations = Vec::new();
        let mut extraction_methods = Vec::new();
        for id in response.references {
            let passage = self.passages.get(id.checked_sub(1)?)?;
            let mut citation = passage.citation.clone();
            citation.after_utf16 = answer.encode_utf16().count().try_into().ok()?;
            if citations.contains(&citation) {
                return None;
            }
            citations.push(citation);
            extraction_methods.push(passage.method);
        }
        Some(Answer {
            text: answer.to_owned(),
            citations,
            extraction_methods,
        })
    }
}
