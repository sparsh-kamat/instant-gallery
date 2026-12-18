//! Background thumbnail loader: LIFO queue + worker pool.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;

use anyhow::Result;

use crate::Rgba;

type Callback = dyn Fn(u64, Result<Rgba>) + Send + Sync + 'static;
type Loader = dyn Fn(&std::path::Path, u32) -> Result<Rgba> + Send + Sync + 'static;

#[derive(Default)]
struct Queue {
    stack: Vec<(u64, PathBuf)>,
    pending: HashSet<u64>,
    shutdown: bool,
}

struct Shared {
    queue: Mutex<Queue>,
    wake: Condvar,
    /// Longest edge asked of the loader; read per job so it can change live.
    size: AtomicU32,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Queue> {
        // A panicking callback must not wedge the whole service.
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub(crate) struct Pool {
    shared: Arc<Shared>,
    workers: Vec<JoinHandle<()>>,
}

pub(crate) fn default_workers() -> usize {
    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    (cores / 2).clamp(2, 8)
}

impl Pool {
    pub(crate) fn new(size: u32, workers: usize, loader: Arc<Loader>, on_ready: Arc<Callback>) -> Pool {
        let shared = Arc::new(Shared { queue: Mutex::new(Queue::default()), wake: Condvar::new(), size: AtomicU32::new(size) });
        let workers = (0..workers.max(1))
            .map(|i| {
                let shared = shared.clone();
                let loader = loader.clone();
                let on_ready = on_ready.clone();
                std::thread::Builder::new()
                    .name(format!("ig-thumb-{i}"))
                    .spawn(move || worker(&shared, &*loader, &*on_ready))
                    .expect("spawning thumbnail worker")
            })
            .collect();
        Pool { shared, workers }
    }

    pub(crate) fn request(&self, key: u64, path: PathBuf) {
        let mut q = self.shared.lock();
        if q.shutdown || !q.pending.insert(key) {
            return;
        }
        q.stack.push((key, path));
        drop(q);
        self.shared.wake.notify_one();
    }

    pub(crate) fn clear_pending(&self) {
        let mut q = self.shared.lock();
        q.stack.clear();
        q.pending.clear();
    }

    /// Applies to jobs that start after this call.
    pub(crate) fn set_size(&self, size: u32) {
        self.shared.size.store(size, Ordering::Relaxed);
    }

    pub(crate) fn size(&self) -> u32 {
        self.shared.size.load(Ordering::Relaxed)
    }

    pub(crate) fn queued(&self) -> usize {
        self.shared.lock().stack.len()
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        {
            let mut q = self.shared.lock();
            q.shutdown = true;
            q.stack.clear();
            q.pending.clear();
        }
        self.shared.wake.notify_all();
        for w in self.workers.drain(..) {
            let _ = w.join();
        }
    }
}

fn worker(shared: &Shared, loader: &Loader, on_ready: &Callback) {
    crate::com::ensure_com();
    loop {
        let (key, path) = {
            let mut q = shared.lock();
            loop {
                if q.shutdown {
                    return;
                }
                if let Some(job) = q.stack.pop() {
                    q.pending.remove(&job.0);
                    break job;
                }
                q = shared.wake.wait(q).unwrap_or_else(|e| e.into_inner());
            }
        };
        let size = shared.size.load(Ordering::Relaxed);
        let result = loader(&path, size);
        on_ready(key, result);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    fn fake_loader() -> Arc<Loader> {
        Arc::new(|p: &std::path::Path, size: u32| {
            std::thread::sleep(Duration::from_millis(5));
            let w = p.to_string_lossy().len() as u32;
            Ok(Rgba { width: w, height: size, pixels: Vec::new() })
        })
    }

    #[test]
    fn lifo_dedupe_and_clear() {
        let (tx, rx) = mpsc::channel::<u64>();
        let tx = Mutex::new(tx);
        // Block the single worker on key 0 so we can arrange the queue.
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let g2 = gate.clone();
        let loader: Arc<Loader> = Arc::new(move |p: &std::path::Path, _| {
            if p.to_str() == Some("first") {
                let (m, c) = &*g2;
                let mut open = m.lock().unwrap();
                while !*open {
                    open = c.wait(open).unwrap();
                }
            }
            Ok(Rgba { width: 1, height: 1, pixels: vec![0; 4] })
        });
        let pool = Pool::new(16, 1, loader, Arc::new(move |k, r: Result<Rgba>| {
            assert!(r.is_ok());
            tx.lock().unwrap().send(k).unwrap();
        }));
        pool.request(0, "first".into());
        // Wait until the worker has taken job 0.
        while pool.queued() > 0 {
            std::thread::sleep(Duration::from_millis(1));
        }
        for k in 1..=5 {
            pool.request(k, format!("p{k}").into());
        }
        pool.request(3, "p3".into()); // duplicate: ignored
        assert_eq!(pool.queued(), 5);
        pool.clear_pending();
        assert_eq!(pool.queued(), 0);
        for k in 10..=13 {
            pool.request(k, format!("p{k}").into());
        }
        {
            let (m, c) = &*gate;
            *m.lock().unwrap() = true;
            c.notify_all();
        }
        let got: Vec<u64> = (0..5).map(|_| rx.recv_timeout(Duration::from_secs(5)).unwrap()).collect();
        assert_eq!(got, vec![0, 13, 12, 11, 10]);
        assert!(rx.recv_timeout(Duration::from_millis(50)).is_err());
    }

    #[test]
    fn set_size_affects_later_jobs() {
        let (tx, rx) = mpsc::channel::<(u64, u32)>();
        let tx = Mutex::new(tx);
        let pool = Pool::new(64, 1, fake_loader(), Arc::new(move |k, r: Result<Rgba>| {
            tx.lock().unwrap().send((k, r.unwrap().height)).unwrap();
        }));
        pool.request(1, "a".into());
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), (1, 64));
        pool.set_size(512);
        assert_eq!(pool.size(), 512);
        pool.request(2, "b".into());
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), (2, 512));
    }

    #[test]
    fn many_workers_deliver_everything_and_drop_joins() {
        let (tx, rx) = mpsc::channel::<(u64, u32)>();
        let tx = Mutex::new(tx);
        let pool = Pool::new(64, 4, fake_loader(), Arc::new(move |k, r: Result<Rgba>| {
            tx.lock().unwrap().send((k, r.unwrap().height)).unwrap();
        }));
        for k in 0..100u64 {
            pool.request(k, format!("x{k}").into());
        }
        let mut seen: Vec<u64> = (0..100).map(|_| rx.recv_timeout(Duration::from_secs(10)).unwrap().0).collect();
        seen.sort_unstable();
        assert_eq!(seen, (0..100).collect::<Vec<_>>());
        drop(pool);
    }
}
