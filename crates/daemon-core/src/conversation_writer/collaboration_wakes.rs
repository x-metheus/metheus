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
            let mut alarm = previous.remove(&item.request).unwrap_or_else(|| Alarm {
                deadline: item.deadline,
                at: Instant::now()
                    + Duration::from_millis(item.deadline.saturating_sub(now).max(0) as u64),
                signal: None,
                queued: false,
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

    pub async fn next(&self) -> (Uuid, i64) {
        let Some((&request, alarm)) = self.0.iter().min_by_key(|(_, alarm)| alarm.at) else {
            return std::future::pending().await;
        };
        tokio::time::sleep_until(alarm.at).await;
        (request, alarm.deadline)
    }

    pub fn contains(&self, request: Uuid) -> bool {
        self.0.contains_key(&request)
    }

    pub fn remove(&mut self, request: Uuid) {
        self.0.remove(&request);
    }
}
