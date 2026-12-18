//! The writer owns timers even while the recipient is busy. Never reset a
//! monotonic deadline when the request moves from answer to delivery to report.
use std::collections::{HashMap, VecDeque};
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::Instant;
use uuid::Uuid;

use crate::runtime_port::CollaborationWake;
use crate::store::collaboration::Scheduled;

#[derive(Default)]
pub(super) struct Wakes(HashMap<Uuid, Alarm>);

struct Alarm {
    deadline: i64,
    at: Instant,
    retry_at: Option<Instant>,
    signal: Option<watch::Sender<()>>,
    queued: bool,
}

impl Wakes {
    pub fn reconcile(&mut self, schedule: Vec<Scheduled>) -> (VecDeque<CollaborationWake>, bool) {
        let mut stopped = false;
        let mut previous = std::mem::take(&mut self.0);
        let mut wakes = VecDeque::new();
        let now = chrono::Utc::now().timestamp_millis();
        for item in schedule {
            let mut alarm = previous.remove(&item.request).unwrap_or_else(|| {
                let at = Instant::now()
                    + Duration::from_millis(item.deadline.saturating_sub(now).max(0) as u64);
                Alarm {
                    deadline: item.deadline,
                    at,
                    retry_at: None,
                    signal: None,
                    queued: false,
                }
            });
            if let Some(work) = item.work {
                if item.queued && !alarm.queued {
                    let (sender, signal) = watch::channel(());
                    alarm.signal = Some(sender);
                    wakes.push_back(CollaborationWake {
                        work,
                        deadline: alarm.at,
                        signal,
                    });
                }
            } else {
                stopped |= alarm.signal.take().is_some();
            }
            alarm.queued = item.queued;
            self.0.insert(item.request, alarm);
        }
        // Dropping absent entries closes their receivers, including siblings
        // stopped by an action on a different card.
        (wakes, stopped || !previous.is_empty())
    }

    pub fn expired(&self, request: Uuid) -> bool {
        self.0
            .get(&request)
            .is_some_and(|alarm| Instant::now() >= alarm.at)
    }

    pub fn claim_deferred(&self, request: Uuid) -> bool {
        self.0
            .get(&request)
            .is_some_and(|alarm| alarm.retry_at.is_some())
    }

    // Keep the original wake at the head of the scheduler. Wake it again
    // after a storage fault, without moving the monotonic cutoff.
    pub fn defer_claim(&mut self, request: Uuid) {
        if let Some(alarm) = self.0.get_mut(&request) {
            alarm.retry_at = Some(alarm.at.min(Instant::now() + Duration::from_secs(1)));
        }
    }

    pub fn defer_expiry(&mut self, request: Uuid) {
        if let Some(alarm) = self.0.get_mut(&request) {
            alarm.retry_at = Some(Instant::now() + Duration::from_secs(1));
        }
    }

    pub async fn next(&mut self) -> Option<(Uuid, i64)> {
        let Some((&request, alarm)) = self
            .0
            .iter_mut()
            .min_by_key(|(_, alarm)| alarm.retry_at.unwrap_or(alarm.at))
        else {
            return std::future::pending().await;
        };
        tokio::time::sleep_until(alarm.retry_at.unwrap_or(alarm.at)).await;
        alarm.retry_at = None;
        (Instant::now() >= alarm.at).then_some((request, alarm.deadline))
    }

    pub fn contains(&self, request: Uuid) -> bool {
        self.0.contains_key(&request)
    }

    pub fn remove(&mut self, request: Uuid) {
        self.0.remove(&request);
    }
}
