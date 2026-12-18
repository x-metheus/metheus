//! Timer and wake metadata only. Reconcile the whole active set after a
//! transition because one group cancellation can stop several workers.
use super::*;
use crate::store::work::{QueuedWork, read_queued};

pub(crate) struct Scheduled {
    pub request: Uuid,
    pub deadline: i64,
    pub work: Option<Work>,
    pub queued: bool,
}

pub(in crate::store) fn active(db: &Connection) -> Result<Vec<Scheduled>> {
    let mut query = db.prepare_cached(
        "SELECT CASE w.kind WHEN 'answer' THEN r.recipient ELSE r.sender END,
                w.message_id, w.kind, w.work_id, r.id, json_extract(r.progress,'$.deadline'), w.status
         FROM collaboration_requests r LEFT JOIN conversation_work w
           ON w.request_id=r.id AND w.status IN ('queued','running')
         WHERE json_extract(r.progress, '$.state.kind') IN ('queued','claimed','pending_delivery')
           AND json_extract(r.progress,'$.deadline') IS NOT NULL ORDER BY w.work_id",
    )?;
    let rows = query.query_map([], |row| {
        let status = row.get::<_, Option<String>>(6)?;
        let work = if status.is_some() {
            let QueuedWork::Collaboration(work) = read_queued(row)? else {
                return Err(rusqlite::Error::InvalidQuery);
            };
            Some(work)
        } else {
            None
        };
        Ok(Scheduled {
            request: Uuid::from_bytes(row.get(4)?),
            deadline: row.get(5)?,
            work,
            queued: status.as_deref() == Some("queued"),
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

impl Store {
    pub(crate) async fn collaboration_schedule(&self) -> Result<Vec<Scheduled>> {
        self.run(|db| active(&db.connection)).await
    }

    /// Only the ordered writer fires monotonic alarms. Check the original
    /// persisted deadline too, including when the wall clock moved backwards.
    pub(crate) async fn expire_collaboration(&self, id: Uuid, deadline: i64) -> Result<()> {
        let changed = self
            .run(move |db| {
                let tx = db.connection.transaction()?;
                let Some(mut request) = load(&tx, id)? else {
                    return Ok(false);
                };
                if request.progress.deadline != Some(deadline)
                    || matches!(
                        request.progress.state,
                        State::Stopped(_) | State::Reported { .. }
                    )
                {
                    return Ok(false);
                }
                attempts::stop(&tx, &mut request, Reason::TimedOut)?;
                tx.commit()?;
                Ok(true)
            })
            .await?;
        if changed {
            self.events_changed();
        }
        Ok(())
    }
}
