// Cost of a spinning barrier, with and without work between.
use std::sync::atomic::{AtomicU32, Ordering::*};
use std::time::Instant;
#[repr(align(128))] struct P(AtomicU32);
extern "C" { fn pthread_set_qos_class_self_np(q: u32, r: i32) -> i32; }
fn main() {
    for n in [1usize, 2, 3, 4, 6, 8, 10] { for work in [0u32, 1000] {
        let mut best = f64::MAX;
        for _ in 0..5 {
            let p: Vec<P> = (0..n).map(|_| P(AtomicU32::new(0))).collect();
            let iters = 200_000u32;
            let t = std::thread::scope(|s| {
                let hs: Vec<_> = (0..n).map(|me| { let p = &p; s.spawn(move || {
                    unsafe { pthread_set_qos_class_self_np(0x21, 0); }
                    let mut x = me as u64; let t = Instant::now();
                    for i in 1..=iters {
                        for _ in 0..work { x = std::hint::black_box(x.wrapping_mul(3)); }
                        p[me].0.store(i, Release);
                        for q in p { while q.0.load(Acquire) < i { std::hint::spin_loop(); } }
                    }
                    std::hint::black_box(x); t.elapsed().as_secs_f64()
                })}).collect();
                hs.into_iter().map(|h| h.join().unwrap()).fold(0.0, f64::max)
            });
            best = f64::min(best, t / iters as f64 * 1e9);
        }
        println!("{n} threads, work {work}: {best:.0} ns per round");
    }}
}
