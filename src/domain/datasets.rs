//! Per-generation parsed-dataset cache — the Rust shape of TS
//! `data/datasetAccess.ts`.
//!
//! TS caches each parsed table in a module-level slot and clears all of them
//! when the activation signature changes. Rust attaches the cache to the
//! `DataView` snapshot instead: one generation → one `Arc<DataView>` → one
//! cache map, so a pointer swap rebuilds naturally and the previous
//! generation's parsed tables are released once in-flight calls finish
//! (nothing survives the last `Arc` reference). Failed loads are not cached
//! — the next call retries, exactly like the TS loader contract.

use std::any::Any;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::Duration;

const SINGLE_FLIGHT_POLL: Duration = Duration::from_millis(20);

#[derive(Default)]
struct SlotState {
    value: Option<Arc<dyn Any + Send + Sync>>,
    loading: bool,
}

#[derive(Default)]
struct DatasetSlot {
    state: Mutex<SlotState>,
    ready: Condvar,
    loaded: AtomicBool,
}

struct LoadGuard<'a> {
    slot: &'a DatasetSlot,
    done: bool,
}

impl Drop for LoadGuard<'_> {
    fn drop(&mut self) {
        if !self.done {
            self.slot
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .loading = false;
            self.slot.ready.notify_all();
        }
    }
}

/// RAII handle for one `DataState` lineage. Shared via `Arc` between the
/// `DataState` and all outstanding `Datasets` snapshots it creates; dropping
/// the final reference retires that lineage's watermarks from process-global
/// diagnostics and story-index registries.
pub(crate) struct LineageToken {
    state_id: u64,
}

impl LineageToken {
    pub(crate) fn new(state_id: u64) -> Self {
        Self { state_id }
    }

    pub(crate) fn id(&self) -> u64 {
        self.state_id
    }
}

impl Drop for LineageToken {
    fn drop(&mut self) {
        if self.state_id != 0 {
            crate::diagnostics::retire_lineage(self.state_id);
            crate::domain::story::search::retire_lineage(self.state_id);
        }
    }
}

pub struct Datasets {
    owner_state_id: u64,
    _lineage_token: Option<Arc<LineageToken>>,
    generation: u64,
    slots: RwLock<HashMap<String, Arc<DatasetSlot>>>,
}

impl Default for Datasets {
    fn default() -> Self {
        Self::new()
    }
}

impl Datasets {
    pub fn new() -> Self {
        Self::with_lineage(0, crate::diagnostics::next_cache_generation())
    }

    pub(crate) fn with_lineage(owner_state_id: u64, generation: u64) -> Self {
        Self {
            owner_state_id,
            _lineage_token: None,
            generation,
            slots: RwLock::new(HashMap::new()),
        }
    }

    pub(crate) fn with_lineage_token(lineage: Arc<LineageToken>, generation: u64) -> Self {
        Self {
            owner_state_id: lineage.id(),
            _lineage_token: Some(lineage),
            generation,
            slots: RwLock::new(HashMap::new()),
        }
    }

    pub(crate) fn lineage(&self) -> (u64, u64) {
        (self.owner_state_id, self.generation)
    }

    fn lookup(&self, name: &str) -> Option<Arc<DatasetSlot>> {
        self.slots
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(name)
            .cloned()
    }

    fn slot(&self, name: &str) -> Arc<DatasetSlot> {
        if let Some(slot) = self.lookup(name) {
            return slot;
        }
        // Another reader may have filled the miss before we acquired the write lock.
        let mut slots = self.slots.write().unwrap_or_else(|e| e.into_inner());
        Arc::clone(slots.entry(name.to_owned()).or_default())
    }

    /// `get_or_load`: return the cached parse, or run `load` once and cache
    /// it. A load returning `Err` leaves the slot empty so later calls retry.
    pub fn get_or_load<T: Send + Sync + 'static>(
        &self,
        name: &str,
        load: impl FnOnce() -> Result<T, String>,
    ) -> Result<Arc<T>, String> {
        self.get_or_load_counted(name, load, |_| 0)
    }

    /// `get_or_load` with a `count_of` hook feeding the /debug/cache
    /// projection (entry count of the cached value, TS `count` semantics).
    /// Hit/miss/load-failure accounting is identical for both entry points.
    pub fn get_or_load_counted<T: Send + Sync + 'static>(
        &self,
        name: &str,
        load: impl FnOnce() -> Result<T, String>,
        count_of: impl FnOnce(&T) -> u64,
    ) -> Result<Arc<T>, String> {
        self.get_or_load_with_metric(name, load, |v| Some(count_of(v)))
    }

    /// Loaded-null variant: caches `Option<T>` while publishing `None` through
    /// the generation gate as `{loaded: false, count: 0}` atomically inside
    /// cache publication (before the final caller cancellation check).
    pub(crate) fn get_or_load_optional<T: Send + Sync + 'static>(
        &self,
        name: &str,
        load: impl FnOnce() -> Result<Option<T>, String>,
        count_of: impl FnOnce(&T) -> u64,
    ) -> Result<Arc<Option<T>>, String> {
        self.get_or_load_with_metric(name, load, |opt| opt.as_ref().map(count_of))
    }

    fn get_or_load_with_metric<T: Send + Sync + 'static>(
        &self,
        name: &str,
        load: impl FnOnce() -> Result<T, String>,
        metric_of: impl FnOnce(&T) -> Option<u64>,
    ) -> Result<Arc<T>, String> {
        // Serialize a cold load per slot, not per dataset collection: derived
        // loaders may acquire other slots in this same generation.
        let slot = self.slot(name);
        let mut state = slot.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            crate::text::cancellation::check()?;
            if let Some(hit) = state.value.as_ref() {
                if let Ok(typed) = Arc::clone(hit).downcast::<T>() {
                    crate::diagnostics::record_hit(name);
                    return Ok(typed);
                }
            }
            if !state.loading {
                state.loading = true;
                break;
            }
            let (next, _) = slot
                .ready
                .wait_timeout(state, SINGLE_FLIGHT_POLL)
                .unwrap_or_else(|e| e.into_inner());
            state = next;
        }
        drop(state);

        let mut guard = LoadGuard {
            slot: &slot,
            done: false,
        };
        crate::diagnostics::record_miss(name);
        let value = match load() {
            Ok(value) => value,
            Err(err) => {
                // Only clear global loaded/count diagnostics on genuine load
                // failures belonging to the current generation.
                if crate::text::cancellation::check().is_ok() {
                    crate::diagnostics::record_load_failed_for_generation(
                        name,
                        self.owner_state_id,
                        self.generation,
                    );
                }
                return Err(err);
            }
        };
        let metric = metric_of(&value);
        let value = Arc::new(value);
        {
            let mut state = slot.state.lock().unwrap_or_else(|e| e.into_inner());
            state.value = Some(Arc::clone(&value) as Arc<dyn Any + Send + Sync>);
            state.loading = false;
            slot.loaded.store(true, Ordering::Release);
            guard.done = true;
            match metric {
                Some(count) => crate::diagnostics::record_loaded_for_generation(
                    name,
                    count,
                    self.owner_state_id,
                    self.generation,
                ),
                None => crate::diagnostics::record_loaded_absent_for_generation(
                    name,
                    self.owner_state_id,
                    self.generation,
                ),
            }
        }
        slot.ready.notify_all();
        crate::text::cancellation::check()?;
        Ok(value)
    }

    /// Per-generation internal state not tracked in `/debug/cache` diagnostics.
    pub(crate) fn get_or_init_state<T: Default + Send + Sync + 'static>(
        &self,
        name: &str,
    ) -> Arc<T> {
        let slot = self.slot(name);
        let mut state = slot.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = state.value.as_ref() {
            if let Ok(typed) = Arc::clone(hit).downcast::<T>() {
                return typed;
            }
        }
        let value = Arc::new(T::default());
        state.value = Some(Arc::clone(&value) as Arc<dyn Any + Send + Sync>);
        slot.loaded.store(true, Ordering::Release);
        value
    }

    /// Look up existing internal state without allocating a slot on steady-state hits.
    pub(crate) fn get_state<T: Send + Sync + 'static>(&self, name: &str) -> Option<Arc<T>> {
        let slot = self.lookup(name)?;
        let state = slot.state.lock().unwrap_or_else(|e| e.into_inner());
        state
            .value
            .as_ref()
            .and_then(|hit| Arc::clone(hit).downcast::<T>().ok())
    }

    /// Atomic per-slot readiness check: true iff `name` already has a published
    /// cache entry in this generation, unaffected by concurrent cache-hit
    /// contention on the slot mutex.
    pub(crate) fn is_loaded(&self, name: &str) -> bool {
        self.slots
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(name)
            .is_some_and(|slot| slot.loaded.load(Ordering::Acquire))
    }

    /// Count published slots without waiting on in-flight loads.
    pub fn len(&self) -> usize {
        self.slots
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|slot| slot.loaded.load(Ordering::Acquire))
            .count()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hot_reads_and_len_proceed_during_a_cold_load() {
        use std::sync::mpsc;
        let ds = Datasets::new();
        let cached = ds.get_or_load("hot", || Ok(42)).unwrap();
        std::thread::scope(|scope| {
            let (started, ready) = mpsc::channel();
            let (release, wait) = mpsc::channel();
            scope.spawn(|| {
                ds.get_or_load("cold", move || {
                    started.send(()).unwrap();
                    wait.recv_timeout(Duration::from_secs(5)).unwrap();
                    Ok(1)
                })
                .unwrap()
            });
            ready.recv_timeout(Duration::from_secs(2)).unwrap();
            // Existing keys must require only shared access to the map.
            let read = ds.slots.read().unwrap();
            let (done, results) = mpsc::channel();
            for _ in 0..4 {
                let done = done.clone();
                let (ds, cached) = (&ds, &cached);
                scope.spawn(move || {
                    assert!(ds.is_loaded("hot"));
                    assert!(!ds.is_loaded("cold"));
                    assert_eq!(ds.len(), 1);
                    let hit = ds.get_or_load("hot", || Ok(0)).unwrap();
                    assert!(Arc::ptr_eq(cached, &hit));
                    done.send(()).unwrap();
                });
            }
            let complete = (0..4).all(|_| results.recv_timeout(Duration::from_secs(2)).is_ok());
            drop(read);
            release.send(()).unwrap();
            assert!(complete);
        });
        assert_eq!(ds.len(), 2);
    }

    #[test]
    fn poisoned_map_and_slot_recover() {
        let ds = Datasets::new();
        let slot = ds.slot("x");
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _write = ds.slots.write().unwrap();
            let _state = slot.state.lock().unwrap();
            panic!("poison locks");
        }));
        assert_eq!(*ds.get_or_load("x", || Ok(1)).unwrap(), 1);
        assert_eq!(*ds.get_or_load("y", || Ok(2)).unwrap(), 2);
        assert_eq!(ds.len(), 2);
    }

    #[test]
    fn caches_success_and_retries_failure() {
        let ds = Datasets::new();
        let mut loads = 0;
        let v = ds
            .get_or_load("x", || {
                loads += 1;
                Ok(vec![1i64])
            })
            .unwrap();
        assert_eq!(*v, vec![1]);
        ds.get_or_load("x", || {
            loads += 1;
            Ok(vec![2i64])
        })
        .unwrap();
        assert_eq!(loads, 1); // cached
        assert_eq!(ds.len(), 1);

        let mut fails = 0;
        let err: Result<Arc<String>, _> = ds.get_or_load("bad", || {
            fails += 1;
            Err("nope".to_string())
        });
        assert!(err.is_err());
        let err: Result<Arc<String>, _> = ds.get_or_load("bad", || {
            fails += 1;
            Err("nope".to_string())
        });
        assert!(err.is_err());
        assert_eq!(fails, 2); // failures are not cached
        assert_eq!(ds.len(), 1); // failed slots do not count as loaded
    }

    #[test]
    fn concurrent_cold_load_shares_one_value_and_allows_dependencies() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Barrier;
        let ds = Arc::new(Datasets::new());
        let loads = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(Barrier::new(8));
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let (ds, loads, barrier) =
                    (Arc::clone(&ds), Arc::clone(&loads), Arc::clone(&barrier));
                std::thread::spawn(move || {
                    barrier.wait();
                    ds.get_or_load("derived", || {
                        loads.fetch_add(1, Ordering::SeqCst);
                        let source = ds.get_or_load("source", || Ok(vec![1, 2, 3]))?;
                        std::thread::sleep(std::time::Duration::from_millis(20));
                        Ok(source)
                    })
                    .unwrap()
                })
            })
            .collect();
        let values: Vec<_> = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect();
        assert_eq!(loads.load(Ordering::SeqCst), 1);
        assert!(values.iter().all(|value| Arc::ptr_eq(value, &values[0])));
        assert_eq!(ds.len(), 2);
    }

    #[test]
    fn cancelled_cold_load_waiter_exits_while_builder_runs() {
        use std::sync::mpsc;

        struct ReleaseOnDrop(Arc<AtomicBool>);
        impl Drop for ReleaseOnDrop {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }

        let ds = Arc::new(Datasets::new());
        let (entered_tx, entered_rx) = mpsc::channel();
        let release = Arc::new(AtomicBool::new(false));
        let release_guard = ReleaseOnDrop(Arc::clone(&release));

        let b_ds = Arc::clone(&ds);
        let b_release = Arc::clone(&release);
        let builder = std::thread::spawn(move || {
            b_ds.get_or_load("slow", || {
                let _ = entered_tx.send(());
                while !b_release.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Ok(vec![42i64])
            })
            .unwrap()
        });
        entered_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("builder should start");

        let token = Arc::new(AtomicBool::new(false));
        let (waiter_tx, waiter_rx) = mpsc::channel();
        let w_ds = Arc::clone(&ds);
        let w_token = Arc::clone(&token);
        let waiter = std::thread::spawn(move || {
            let _scope = crate::text::cancellation::Scope::enter(w_token);
            let res = w_ds.get_or_load("slow", || Ok(vec![99i64]));
            let _ = waiter_tx.send(res);
        });
        std::thread::sleep(Duration::from_millis(15));
        token.store(true, Ordering::Release);

        // Waiter must exit promptly (bounded wait) while builder is still blocked.
        let waiter_res = waiter_rx.recv_timeout(Duration::from_secs(2));
        let builder_still_blocked = !release.load(Ordering::Acquire);
        drop(release_guard);
        let built = builder.join().unwrap();
        let _ = waiter.join();

        let waiter_err = waiter_res
            .expect("cancelled waiter timed out while builder was running")
            .expect_err("cancelled waiter must fail");
        assert!(!waiter_err.is_empty());
        assert!(builder_still_blocked);
        assert_eq!(*built, vec![42]);
    }

    #[test]
    fn completed_raw_load_is_cached_for_fresh_callers_even_when_initiator_expires() {
        let ds = Datasets::new();
        let token = Arc::new(AtomicBool::new(false));
        let err = {
            let _scope = crate::text::cancellation::Scope::enter(Arc::clone(&token));
            ds.get_or_load("raw_table", || {
                token.store(true, Ordering::Release);
                Ok(vec![1i64, 2, 3])
            })
        }
        .expect_err("expired initiator still observes cancellation");
        assert!(!err.is_empty());
        assert!(ds.is_loaded("raw_table"));
        let cached = ds
            .get_or_load("raw_table", || Ok(vec![99i64]))
            .expect("fresh caller reuses completed raw load");
        assert_eq!(*cached, vec![1, 2, 3]);
    }
}
