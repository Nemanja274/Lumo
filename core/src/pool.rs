//! Mali bazeni niti za blokirajuće mrežne poslove (kao ThreadPoolExecutor u Python verziji).

use crossbeam_channel::{unbounded, Receiver, Sender};
use std::sync::OnceLock;

type Job = Box<dyn FnOnce() + Send + 'static>;

pub struct Pool {
    tx: Sender<Job>,
}

impl Pool {
    pub fn new(threads: usize, name: &str) -> Pool {
        let (tx, rx) = unbounded::<Job>();
        // 512 KB stek na svim platformama (Linux alocira fizičke stranice tek po potrebi,
        // a SyncTracker + realfft na 32-bitnom Androidu ne smeju da udare u 256 KB granicu).
        let stack = 512 * 1024;
        for i in 0..threads.max(1) {
            let rx = rx.clone();
            let _ = std::thread::Builder::new()
                .name(format!("{name}-{i}"))
                .stack_size(stack)
                .spawn(move || {
                    while let Ok(job) = rx.recv() {
                        // panika u jednom poslu ne sme da ubije nit bazena
                        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
                    }
                });
        }
        Pool { tx }
    }

    pub fn execute(&self, f: impl FnOnce() + Send + 'static) {
        let _ = self.tx.send(Box::new(f));
    }

    /// Pokreće posao i vraća kanal sa rezultatom.
    pub fn submit<T: Send + 'static>(&self, f: impl FnOnce() -> T + Send + 'static) -> Receiver<T> {
        let (tx, rx) = crossbeam_channel::bounded(1);
        self.execute(move || {
            let _ = tx.send(f());
        });
        rx
    }
}

/// Mrežni poslovi addona (redovi kataloga, izvori, titlovi).
pub fn net() -> &'static Pool {
    static P: OnceLock<Pool> = OnceLock::new();
    P.get_or_init(|| {
        let n = if cfg!(target_os = "android") { 4 } else { 6 };
        Pool::new(n, "addon-net")
    })
}

/// Opšti pozadinski poslovi (keš, Stremio, slike...).
pub fn bg() -> &'static Pool {
    static P: OnceLock<Pool> = OnceLock::new();
    P.get_or_init(|| {
        let n = if cfg!(target_os = "android") { 2 } else { 3 };
        Pool::new(n, "lumo-bg")
    })
}

/// Paralelno izvršava `f` nad stavkama i vraća rezultate istim redom.
pub fn map_ordered<I: Send + 'static, T: Send + 'static>(
    pool: &Pool,
    items: Vec<I>,
    f: impl Fn(I) -> T + Send + Sync + 'static,
) -> Vec<T> {
    let f = std::sync::Arc::new(f);
    let rxs: Vec<_> = items
        .into_iter()
        .map(|it| {
            let f = f.clone();
            pool.submit(move || f(it))
        })
        .collect();
    rxs.into_iter().filter_map(|r| r.recv().ok()).collect()
}
