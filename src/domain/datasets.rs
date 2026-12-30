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
use std::sync::{Arc, Condvar, Mutex};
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
            if let Ok(mut state) = self.slot.state.lock() {
                state.loading = false;
            }
            self.slot.ready.notify_all();
        }
    }
}

#[derive(Default)]
pub struct Datasets {
    slots: Mutex<HashMap<String, Arc<DatasetSlot>>>,
}

impl Datasets {
    pub fn new() -> Self {
        Self::default()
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
        // Serialize a cold load per slot, not per dataset collection: derived
        // loaders may acquire other slots in this same generation.
        let slot = {
            let mut slots = self.slots.lock().expect("datasets lock");
            Arc::clone(slots.entry(name.to_string()).or_default())
        };
        let mut state = slot.state.lock().expect("dataset slot lock");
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
                .expect("dataset slot lock");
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
                crate::diagnostics::record_load_failed(name);
                return Err(err);
            }
        };
        // Never publish a derived value built while cancelled: optional inner
        // dataset lookups (such as operator names in mode providers) may have
        // returned a cancellation error that the provider downgraded with `.ok()`.
        // Avoid calling `record_load_failed` here so a cancelled older
        // generation cannot clear a newer generation's already-published slot
        // metrics in `/debug/cache`.
        crate::text::cancellation::check()?;
        let count = count_of(&value);
        let value = Arc::new(value);
        {
            let mut state = slot.state.lock().expect("dataset slot lock");
            state.value = Some(Arc::clone(&value) as Arc<dyn Any + Send + Sync>);
            state.loading = false;
            slot.loaded.store(true, Ordering::Release);
            guard.done = true;
            crate::diagnostics::record_loaded(name, count);
        }
        slot.ready.notify_all();
        Ok(value)
    }

    /// Per-generation internal state not tracked in `/debug/cache` diagnostics.
    pub(crate) fn get_or_init_state<T: Default + Send + Sync + 'static>(
        &self,
        name: &str,
    ) -> Arc<T> {
        let slot = {
            let mut slots = self.slots.lock().expect("datasets lock");
            Arc::clone(slots.entry(name.to_string()).or_default())
        };
        let mut state = slot.state.lock().expect("dataset slot lock");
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

    /// Lock-free readiness check: true iff `name` already has a published
    /// cache entry in this generation, unaffected by concurrent cache-hit
    /// contention on the slot mutex.
    pub(crate) fn is_loaded(&self, name: &str) -> bool {
        let slot = {
            let slots = self.slots.lock().expect("datasets lock");
            slots.get(name).cloned()
        };
        slot.is_some_and(|slot| slot.loaded.load(Ordering::Acquire))
    }

    /// Slot count (diagnostics / tests).
    pub fn len(&self) -> usize {
        let slots: Vec<_> = self
            .slots
            .lock()
            .expect("datasets lock")
            .values()
            .cloned()
            .collect();
        slots
            .iter()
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
    fn cancelled_outer_load_does_not_publish_incomplete_projection() {
        let ds = Datasets::new();
        let token = Arc::new(AtomicBool::new(false));
        let err = {
            let _scope = crate::text::cancellation::Scope::enter(Arc::clone(&token));
            ds.get_or_load("mode_projection", || {
                token.store(true, Ordering::Release);
                // Simulate an optional dependency lookup that suppressed
                // cancellation via `.ok()` and returned partial data.
                let _missing = ds
                    .get_or_load::<Vec<i64>>("character_table", || Ok(vec![1]))
                    .ok();
                Ok(vec![0i64])
            })
        }
        .expect_err("cancelled load must not publish incomplete value");
        assert!(!err.is_empty());
        assert!(!ds.is_loaded("mode_projection"));
        assert!(!ds.is_loaded("character_table"));
    }
}
