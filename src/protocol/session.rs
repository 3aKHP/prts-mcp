//! HTTP legacy session table with idle eviction (server.ts semantics):
//! last-activity refresh on POST, timer re-armed for the remaining
//! idle budget (#193), eviction removes the session exactly once.
//!
//! Lock discipline: the mutex only guards the map; message dispatch runs
//! outside it on cloned state, and results are written back afterwards.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use tokio::sync::{watch, Mutex};
use tokio::time::Instant;

use crate::diagnostics::{RuntimeMetrics, SessionSnapshot};
use crate::protocol::dispatch::ConnectionState;
use crate::tools::output::OutputChannel;

pub(super) const MAX_SESSIONS: usize = 1024;

pub struct Session {
    pub state: ConnectionState,
    pub channel: OutputChannel,
    last_activity: Instant,
    // A strict LRU order even when the clock gives multiple POSTs the same time.
    activity_order: u64,
    // The only sender. Dropping the map entry wakes all GETs and the watchdog.
    lifetime: watch::Sender<()>,
    /// (created, last_activity) epoch ms — the /debug/metrics observations.
    observed: (u64, u64),
}

fn epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub struct SessionTable {
    timeout: Option<Duration>,
    timeout_ms: Option<f64>,
    inner: Mutex<HashMap<String, Session>>,
    activity_order: AtomicU64,
    metrics: Option<Arc<RuntimeMetrics>>,
}

impl SessionTable {
    pub fn new(timeout_ms: Option<f64>) -> Self {
        Self::with_metrics(timeout_ms, None)
    }

    pub fn with_metrics(timeout_ms: Option<f64>, metrics: Option<Arc<RuntimeMetrics>>) -> Self {
        Self {
            timeout: timeout_ms
                .filter(|t| *t > 0.0)
                .map(|t| Duration::from_millis(t.max(0.0) as u64)),
            // Snapshot echoes null when disabled (server.ts passes
            // SESSION_IDLE_TIMEOUT_MS > 0 ? value : null).
            timeout_ms: timeout_ms.filter(|t| *t > 0.0),
            inner: Mutex::new(HashMap::new()),
            activity_order: AtomicU64::new(0),
            metrics,
        }
    }

    /// Register a fresh session for an arriving initialize; spawns the idle
    /// watchdog when eviction is enabled.
    pub async fn create(self: &Arc<Self>, channel: OutputChannel) -> String {
        let id = uuid::Uuid::new_v4().to_string();
        let (lifetime, closed) = watch::channel(());
        let mut sessions = self.inner.lock().await;
        if sessions.len() >= MAX_SESSIONS {
            let oldest = sessions
                .iter()
                .min_by_key(|(_, session)| session.activity_order)
                .expect("at capacity")
                .0
                .clone();
            self.evict(&mut sessions, &oldest);
        }
        let now = epoch_ms();
        sessions.insert(
            id.clone(),
            Session {
                state: ConnectionState::default(),
                channel,
                last_activity: Instant::now(),
                activity_order: self.activity_order.fetch_add(1, Ordering::Relaxed),
                lifetime,
                observed: (now, now),
            },
        );
        if let Some(metrics) = &self.metrics {
            metrics.session_initialized();
        }
        drop(sessions);
        if let Some(timeout) = self.timeout {
            tokio::spawn(idle_watchdog(
                Arc::downgrade(self),
                id.clone(),
                timeout,
                closed,
            ));
        }
        id
    }

    /// Touch the session and clone its protocol state + channel.
    pub async fn touch(&self, id: &str) -> Option<(ConnectionState, OutputChannel)> {
        let mut guard = self.inner.lock().await;
        let session = guard.get_mut(id)?;
        session.last_activity = Instant::now();
        session.activity_order = self.activity_order.fetch_add(1, Ordering::Relaxed);
        session.observed.1 = epoch_ms();
        Some((session.state.clone(), session.channel))
    }

    /// Channel only (used when re-resolving per-request state is not needed).
    pub async fn channel_of(&self, id: &str) -> Option<OutputChannel> {
        self.inner.lock().await.get(id).map(|s| s.channel)
    }

    pub async fn set_state(&self, id: &str, state: ConnectionState) {
        if let Some(session) = self.inner.lock().await.get_mut(id) {
            session.state = state;
        }
    }

    pub async fn contains(&self, id: &str) -> bool {
        self.inner.lock().await.contains_key(id)
    }

    /// Check membership and subscribe under one lock, without refreshing idle time.
    pub async fn subscribe(&self, id: &str) -> Option<watch::Receiver<()>> {
        self.inner
            .lock()
            .await
            .get(id)
            .map(|s| s.lifetime.subscribe())
    }

    pub async fn remove(&self, id: &str) -> bool {
        let mut sessions = self.inner.lock().await;
        if sessions.remove(id).is_none() {
            return false;
        }
        if let Some(metrics) = &self.metrics {
            metrics.session_closed();
        }
        true
    }

    fn evict(&self, sessions: &mut HashMap<String, Session>, id: &str) {
        if sessions.remove(id).is_some() {
            if let Some(metrics) = &self.metrics {
                // TS counts both sessionEvicted and the resulting onclose.
                metrics.session_evicted();
                metrics.session_closed();
            }
        }
    }

    /// The configured idle timeout (ms), for the metrics snapshot's
    /// `sessions.idle_timeout_ms` (null when eviction is disabled).
    pub fn idle_timeout_ms(&self) -> Option<f64> {
        self.timeout_ms
    }

    /// (created_ms, last_activity_ms) for every live session — the
    /// /debug/metrics session observations (no ids, no payloads).
    pub async fn observations(&self) -> Vec<(u64, u64)> {
        self.inner
            .lock()
            .await
            .values()
            .map(|s| s.observed)
            .collect()
    }

    /// Capture live session observations, wall-clock timestamp, and cumulative
    /// session counters atomically under the session-table lock.
    pub async fn snapshot_for_metrics(&self) -> SessionSnapshot {
        let sessions = self.inner.lock().await;
        let observations = sessions.values().map(|s| s.observed).collect();
        let observed_at_ms = epoch_ms();
        let (initialized_total, closed_total, evicted_total) = self
            .metrics
            .as_deref()
            .map(RuntimeMetrics::session_totals)
            .unwrap_or((0, 0, 0));
        SessionSnapshot {
            observations,
            observed_at_ms,
            initialized_total,
            closed_total,
            evicted_total,
        }
    }
}

/// Fire at most `timeout` after the last activity; on wake, either evict or
/// re-arm for whatever budget remains.
async fn idle_watchdog(
    table: Weak<SessionTable>,
    id: String,
    timeout: Duration,
    mut closed: watch::Receiver<()>,
) {
    let mut delay = timeout;
    loop {
        tokio::select! {
            _ = closed.changed() => break,
            _ = tokio::time::sleep(delay) => {}
        }
        let Some(table) = table.upgrade() else {
            break;
        };
        let mut guard = table.inner.lock().await;
        let Some(session) = guard.get(&id) else {
            break;
        };
        let idle = session.last_activity.elapsed();
        if idle >= timeout {
            crate::log_info(&format!(
                "Session {id} idle for {}s — evicting.",
                ((idle.as_secs_f64() * 1000.0).round() / 1000.0).round()
            ));
            table.evict(&mut guard, &id);
            break;
        }
        delay = timeout - idle;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn capacity_evicts_least_recent_post_and_releases_watchdog() {
        let metrics = Arc::new(RuntimeMetrics::new([]));
        let sessions = Arc::new(SessionTable::with_metrics(
            Some(60_000.0),
            Some(metrics.clone()),
        ));
        let first = sessions.create(OutputChannel::Content).await;
        let second = sessions.create(OutputChannel::Content).await;
        for _ in 2..MAX_SESSIONS {
            sessions.create(OutputChannel::Content).await;
        }
        sessions.touch(&first).await.unwrap();
        let mut closed = sessions.subscribe(&second).await.unwrap();
        let newest = sessions.create(OutputChannel::Content).await;
        assert!(closed.changed().await.is_err());
        assert!(sessions.contains(&first).await);
        assert!(sessions.contains(&newest).await);
        assert!(sessions.touch(&second).await.is_none());
        assert!(!sessions.remove(&second).await);
        // Paused time advances only after all ready watchdogs have run.
        tokio::time::sleep(Duration::from_millis(1)).await;
        assert_eq!(
            tokio::runtime::Handle::current()
                .metrics()
                .num_alive_tasks(),
            MAX_SESSIONS
        );
        let snapshot = metrics.snapshot(
            "test",
            sessions.idle_timeout_ms(),
            &sessions.observations().await,
        );
        assert_eq!(snapshot["sessions"]["active"], MAX_SESSIONS);
        assert_eq!(snapshot["sessions"]["evicted_total"], 1);
        assert_eq!(snapshot["sessions"]["closed_total"], 1);
    }

    #[tokio::test(start_paused = true)]
    async fn delete_releases_watchdog_and_receivers_before_timeout() {
        let runtime = tokio::runtime::Handle::current().metrics();
        let baseline = runtime.num_alive_tasks();
        let sessions = Arc::new(SessionTable::new(Some(86_400_000.0)));
        let id = sessions.create(OutputChannel::Content).await;
        let mut closed = sessions.subscribe(&id).await.unwrap();
        tokio::task::yield_now().await;
        assert_eq!(runtime.num_alive_tasks(), baseline + 1);
        assert!(sessions.remove(&id).await);
        assert!(!sessions.remove(&id).await);
        assert!(closed.changed().await.is_err());
        tokio::task::yield_now().await;
        assert_eq!(runtime.num_alive_tasks(), baseline);
        assert!(sessions.subscribe(&id).await.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn only_post_refreshes_idle_deadline_and_eviction_counts_once() {
        let metrics = Arc::new(RuntimeMetrics::new([]));
        let sessions = Arc::new(SessionTable::with_metrics(
            Some(1000.0),
            Some(metrics.clone()),
        ));
        let id = sessions.create(OutputChannel::Content).await;
        tokio::time::sleep(Duration::from_millis(600)).await;
        sessions.touch(&id).await.unwrap();
        tokio::time::sleep(Duration::from_millis(600)).await;
        let mut closed = sessions.subscribe(&id).await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(500), closed.changed())
                .await
                .unwrap()
                .is_err()
        );
        assert!(!sessions.remove(&id).await);
        let snapshot = metrics.snapshot(
            crate::SERVER_VERSION,
            sessions.idle_timeout_ms(),
            &sessions.observations().await,
        );
        assert_eq!(snapshot["sessions"]["active"], 0);
        assert_eq!(snapshot["sessions"]["closed_total"], 1);
        assert_eq!(snapshot["sessions"]["evicted_total"], 1);
    }
}
