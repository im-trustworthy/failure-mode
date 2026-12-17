use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use fm_core::{IngestQueueStats, UnredactedRun};
use serde_json::json;
use tokio::sync::{Mutex, Notify};
use tokio::task::JoinHandle;

use crate::pipeline;
use crate::state::{AppState, ProblemKind};

/// Default bounded capacity for background fail-open ingestion.
pub const DEFAULT_INGEST_QUEUE_CAPACITY: usize = 512;

#[derive(Debug)]
pub struct QueuedRunItem {
    pub actor: String,
    pub source: &'static str,
    pub run: UnredactedRun,
}

/// Bounded, drop-oldest ingestion queue decoupling HTTP/OTLP ingress from redaction,
/// Tier-1/Tier-2 analysis, and SQLite writes so slow critics or disk contention never
/// stall an agent.
#[derive(Clone, Debug)]
pub struct IngestQueue {
    inner: Arc<IngestQueueInner>,
}

#[derive(Debug)]
struct IngestQueueInner {
    capacity: usize,
    buf: Mutex<VecDeque<QueuedRunItem>>,
    notify: Notify,
    enqueued: AtomicU64,
    processed: AtomicU64,
    dropped_oldest: AtomicU64,
    failed: AtomicU64,
}

impl IngestQueue {
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            inner: Arc::new(IngestQueueInner {
                capacity: cap,
                buf: Mutex::new(VecDeque::with_capacity(cap.min(1024))),
                notify: Notify::new(),
                enqueued: AtomicU64::new(0),
                processed: AtomicU64::new(0),
                dropped_oldest: AtomicU64::new(0),
                failed: AtomicU64::new(0),
            }),
        }
    }

    /// Queues a run for `state` and reports a problem when an older run had to be dropped to
    /// make room, so a dropped run is never only a counter. Returns `true` if one was dropped.
    pub async fn push_for(&self, state: &AppState, item: QueuedRunItem) -> bool {
        let evicted = self.push_drop_oldest(item).await;
        if evicted {
            tracing::warn!(
                capacity = self.inner.capacity,
                "Ingest queue is full; dropped the oldest queued run"
            );
            state.report_problem(
                ProblemKind::IngestDropped,
                &format!("The queue holds {} runs and was full", self.inner.capacity),
            );
        }
        evicted
    }

    /// Pushes an item onto the bounded queue using drop-oldest backpressure.
    /// Returns `true` if an older queued item was evicted to make room.
    pub async fn push_drop_oldest(&self, item: QueuedRunItem) -> bool {
        let mut guard = self.inner.buf.lock().await;
        let mut evicted = false;
        if guard.len() >= self.inner.capacity {
            guard.pop_front();
            self.inner.dropped_oldest.fetch_add(1, Ordering::Relaxed);
            evicted = true;
        }
        guard.push_back(item);
        self.inner.enqueued.fetch_add(1, Ordering::Relaxed);
        drop(guard);
        self.inner.notify.notify_one();
        evicted
    }

    pub async fn stats(&self) -> IngestQueueStats {
        let depth = self.inner.buf.lock().await.len();
        IngestQueueStats {
            capacity: self.inner.capacity,
            queue_depth: depth,
            enqueued: self.inner.enqueued.load(Ordering::Relaxed),
            processed: self.inner.processed.load(Ordering::Relaxed),
            dropped_oldest: self.inner.dropped_oldest.load(Ordering::Relaxed),
            failed: self.inner.failed.load(Ordering::Relaxed),
        }
    }

    /// Spawns the background drain worker that processes queued runs through `pipeline::analyze_and_store`.
    pub fn spawn_worker(&self, state: AppState) -> JoinHandle<()> {
        let inner = Arc::clone(&self.inner);
        tokio::spawn(async move {
            loop {
                let next_item = {
                    let mut guard = inner.buf.lock().await;
                    guard.pop_front()
                };

                let Some(item) = next_item else {
                    // The queue has caught up, so nothing is being dropped any more.
                    state.resolve_problem(ProblemKind::IngestDropped);
                    inner.notify.notified().await;
                    continue;
                };

                match pipeline::analyze_and_store(&state, item.run).await {
                    Ok(analyzed) => {
                        state.resolve_problem(ProblemKind::IngestFailed);
                        let _ = state
                            .audit_event(
                                &item.actor,
                                Some(&analyzed.run.identity.department_id),
                                "run.ingested",
                                "run",
                                &analyzed.run.id.to_string(),
                                json!({
                                    "source": item.source,
                                    "queued": true,
                                    "agent_id": analyzed.run.identity.agent_id,
                                    "verdict_status": analyzed.report.status,
                                    "secrets_scrubbed": analyzed.run.redaction_summary.secrets_scrubbed,
                                    "failure_codes": analyzed.report.engineering.failure_codes,
                                }),
                            )
                            .await;
                        inner.processed.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(err) => {
                        inner.failed.fetch_add(1, Ordering::Relaxed);
                        state.report_problem(ProblemKind::IngestFailed, &format!("{err:?}"));
                        tracing::warn!(
                            error = ?err,
                            source = item.source,
                            "Background fail-open ingest worker failed to process run"
                        );
                    }
                }
            }
        })
    }
}
