//! Profiling probes (build with --features prof; off = zero cost). Each probe records calls, inclusive time and
//! exclusive ("self") time, i.e. minus the time of probes nested inside it. Timed with the CPU timestamp counter
//! (a few ns per probe), so probes can sit in hot functions. Run single-threaded (jobs 1) for clean numbers.
#[cfg(feature = "prof")]
pub mod imp {
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::OnceLock;

    pub const N: usize = 40;
    pub const NAMES: [&str; N] = [
        "find_combo_raw", "tutor_whatif", "setup_channel", "clone", "plan_value", "next_turn_combo", "molt_probe",
        "rollout", "fc_candidates", "fc_simulate", "state_hash", "whatif_can_help", "fail_prefix", "fail_pre", "fail_czc",
        "fail_loop", "find_combo(cache)", "whatif_extra", "check_once", "determinize", "begin_turn", "end_turn",
        "main_phase", "main_loop step", "mill/shuffle", "maybe_plan", "spare_reserve", "combo_possible_soon",
        "a_cast_shigeki", "a_spin", "a_mill", "a_ramp/big_ramp", "a_regrowth_value", "a_channel_value",
        "a_keeper/setup", "a_molt", "a_other", "choose", "keep_decision", "snap/restore",
    ];
    pub static TICKS: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];
    pub static SELF: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];
    pub static CALLS: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];
    static T0: OnceLock<(std::time::Instant, u64)> = OnceLock::new();

    thread_local! {
        static STACK: RefCell<Vec<u64>> = RefCell::new(Vec::with_capacity(64)); // child ticks per open probe
    }

    #[inline]
    fn now() -> u64 {
        #[cfg(target_arch = "x86_64")]
        unsafe {
            core::arch::x86_64::_rdtsc()
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            T0.get_or_init(|| (std::time::Instant::now(), 0)).0.elapsed().as_nanos() as u64
        }
    }

    pub struct Guard(usize, u64);
    impl Drop for Guard {
        #[inline]
        fn drop(&mut self) {
            let el = now() - self.1;
            let child = STACK.with(|s| {
                let mut s = s.borrow_mut();
                let c = s.pop().unwrap();
                if let Some(p) = s.last_mut() {
                    *p += el;
                }
                c
            });
            TICKS[self.0].fetch_add(el, Ordering::Relaxed);
            SELF[self.0].fetch_add(el.saturating_sub(child), Ordering::Relaxed);
            CALLS[self.0].fetch_add(1, Ordering::Relaxed);
        }
    }
    #[inline]
    pub fn start(i: usize) -> Guard {
        T0.get_or_init(|| (std::time::Instant::now(), now()));
        STACK.with(|s| s.borrow_mut().push(0));
        Guard(i, now())
    }
    pub fn count(i: usize) {
        CALLS[i].fetch_add(1, Ordering::Relaxed);
    }
    pub fn report() {
        let (t0, k0) = *T0.get_or_init(|| (std::time::Instant::now(), now()));
        let ns = t0.elapsed().as_nanos().max(1) as f64;
        let per_s = (now() - k0) as f64 / ns * 1e9; // ticks per second
        let mut rows: Vec<usize> = (0..N).filter(|&i| CALLS[i].load(Ordering::Relaxed) > 0).collect();
        rows.sort_by_key(|&i| std::cmp::Reverse(SELF[i].load(Ordering::Relaxed)));
        eprintln!("{:>20} {:>9} {:>9} {:>11} {:>9}", "probe", "self s", "incl s", "calls", "self us/c");
        for i in rows {
            let (sf, inc, c) = (SELF[i].load(Ordering::Relaxed) as f64, TICKS[i].load(Ordering::Relaxed) as f64, CALLS[i].load(Ordering::Relaxed));
            eprintln!("{:>20} {:>9.3} {:>9.3} {:>11} {:>9.2}", NAMES[i], sf / per_s, inc / per_s, c, sf / per_s / c as f64 * 1e6);
        }
    }
}

#[macro_export]
macro_rules! prof {
    ($i:expr) => {
        #[cfg(feature = "prof")]
        let _g = $crate::prof::imp::start($i);
    };
}
