//! Bounded scoped-thread helper for parallelizing independent manifest/filesystem scans
//! while preserving deterministic input order.

use std::sync::atomic::{AtomicUsize, Ordering};

fn scan_workers(len: usize) -> usize {
    if len <= 1 {
        return len;
    }
    std::thread::available_parallelism()
        .map_or(2, |n| n.get().clamp(2, 4))
        .min(len)
}

pub(crate) fn par_filter_map<T: Sync, R: Send>(
    items: &[T],
    f: impl Fn(&T) -> Option<R> + Sync,
) -> Vec<R> {
    let workers = scan_workers(items.len());
    if workers <= 1 {
        return items.iter().filter_map(f).collect();
    }
    let next = AtomicUsize::new(0);
    let mut results = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            handles.push(scope.spawn(|| {
                let mut local = Vec::new();
                loop {
                    let idx = next.fetch_add(1, Ordering::Relaxed);
                    let Some(item) = items.get(idx) else {
                        break;
                    };
                    if let Some(val) = f(item) {
                        local.push((idx, val));
                    }
                }
                local
            }));
        }
        let mut all = Vec::new();
        for handle in handles {
            if let Ok(mut batch) = handle.join() {
                all.append(&mut batch);
            }
        }
        all
    });
    results.sort_by_key(|(idx, _)| *idx);
    results.into_iter().map(|(_, val)| val).collect()
}
