use std::any::Any;
use std::collections::BTreeMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::time::{Duration, Instant};

use rand::rngs::StdRng;
use rand::SeedableRng;

pub(crate) const HANG_LIMIT: Duration = Duration::from_secs(2);
pub(crate) const SMALL_INPUT_BYTES: usize = 100 * 1024;
const SWEEP_SEED: u64 = 0x00A5_7B0B_0F17_2026;

pub(crate) fn seeded(stream: u64) -> StdRng {
    StdRng::seed_from_u64(SWEEP_SEED ^ stream.wrapping_mul(0x9E37_79B9_7F4A_7C15))
}

fn panic_message(payload: &(dyn Any + Send)) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        return (*text).to_string();
    }
    if let Some(text) = payload.downcast_ref::<String>() {
        return text.clone();
    }
    "non-text panic payload".to_string()
}

pub(crate) trait Outcome {
    fn accepted(&self) -> bool;
}

impl<T, E> Outcome for Result<T, E> {
    fn accepted(&self) -> bool {
        self.is_ok()
    }
}

impl<T> Outcome for Option<T> {
    fn accepted(&self) -> bool {
        self.is_some()
    }
}

impl<T> Outcome for Vec<T> {
    fn accepted(&self) -> bool {
        !self.is_empty()
    }
}

impl Outcome for bool {
    fn accepted(&self) -> bool {
        *self
    }
}

pub(crate) struct Sweep {
    pub inputs: usize,
    pub calls: usize,
    hang_limit: Duration,
    findings: Vec<String>,
    per_entry: BTreeMap<&'static str, (usize, usize)>,
    slowest: Vec<(Duration, String)>,
}

impl Default for Sweep {
    fn default() -> Self {
        Self::with_hang_limit(HANG_LIMIT)
    }
}

impl Sweep {
    pub(crate) fn with_hang_limit(hang_limit: Duration) -> Self {
        Self { inputs: 0, calls: 0, hang_limit, findings: Vec::new(), per_entry: BTreeMap::new(), slowest: Vec::new() }
    }

    pub(crate) fn input(&mut self) {
        self.inputs += 1;
    }

    pub(crate) fn call<T: Outcome>(&mut self, case: &str, input_len: usize, entry: &'static str, body: impl FnOnce() -> T) -> Option<T> {
        self.calls += 1;
        self.per_entry.entry(entry).or_default().0 += 1;
        let started = Instant::now();
        let outcome = catch_unwind(AssertUnwindSafe(body));
        let elapsed = started.elapsed();
        self.keep_if_slowest(elapsed, entry, case);
        match outcome {
            Err(payload) => {
                self.findings
                    .push(format!("PANIC in {entry} on {case}: {}", panic_message(payload.as_ref())));
                None
            }
            Ok(value) => {
                if input_len < SMALL_INPUT_BYTES && elapsed > self.hang_limit {
                    self.findings
                        .push(format!("SLOW {entry} on {case}: {elapsed:?} for {input_len} bytes"));
                }
                if value.accepted() {
                    self.per_entry.entry(entry).or_default().1 += 1;
                }
                Some(value)
            }
        }
    }

    fn keep_if_slowest(&mut self, elapsed: Duration, entry: &str, case: &str) {
        const KEPT: usize = 3;
        if self.slowest.len() == KEPT && self.slowest[KEPT - 1].0 >= elapsed {
            return;
        }
        self.slowest.push((elapsed, format!("{entry} on {case}")));
        self.slowest.sort_by(|a, b| b.0.cmp(&a.0));
        self.slowest.truncate(KEPT);
    }

    pub(crate) fn summary(&self, reader: &str) -> String {
        let entries: Vec<String> = self
            .per_entry
            .iter()
            .map(|(entry, (calls, accepted))| format!("  {entry}: {accepted} of {calls} calls accepted"))
            .collect();
        let slowest: Vec<String> = self.slowest.iter().map(|(elapsed, call)| format!("  slowest {elapsed:?}: {call}")).collect();
        format!("{reader}: {} mutated inputs, {} calls\n{}\n{}", self.inputs, self.calls, entries.join("\n"), slowest.join("\n"))
    }

    pub(crate) fn assert_clean(&self, reader: &str) {
        assert!(
            self.findings.is_empty(),
            "{reader}: {} findings over {} mutated inputs and {} calls:\n{}",
            self.findings.len(),
            self.inputs,
            self.calls,
            self.findings.join("\n")
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failure_report(sweep: &Sweep) -> String {
        let payload = catch_unwind(AssertUnwindSafe(|| sweep.assert_clean("probe"))).expect_err("the sweep must fail");
        panic_message(payload.as_ref())
    }

    #[test]
    fn a_panicking_entry_point_fails_the_sweep_with_its_case_and_message() {
        let mut sweep = Sweep::default();
        let result: Option<Result<(), ()>> = sweep.call("seed A / NAXIS1 = -1", 10, "probe::reader", || panic!("index out of bounds"));
        assert!(result.is_none());
        let report = failure_report(&sweep);
        for expected in ["PANIC in probe::reader", "seed A / NAXIS1 = -1", "index out of bounds"] {
            assert!(report.contains(expected), "{report}");
        }
    }

    #[test]
    fn a_small_input_slower_than_the_limit_fails_the_sweep_and_a_large_one_does_not() {
        let mut sweep = Sweep::with_hang_limit(Duration::from_millis(5));
        let slow = || -> Result<(), ()> {
            std::thread::sleep(Duration::from_millis(20));
            Ok(())
        };
        sweep.call("large", SMALL_INPUT_BYTES, "probe::reader", slow);
        sweep.assert_clean("large inputs are not timed");
        sweep.call("small", 10, "probe::reader", slow);
        assert!(failure_report(&sweep).contains("SLOW probe::reader on small"));
    }

    #[test]
    fn accepted_results_are_counted_per_entry_point() {
        let mut sweep = Sweep::default();
        sweep.call("a", 1, "probe::reader", || Ok::<_, ()>(1));
        sweep.call("b", 1, "probe::reader", || Err::<u8, _>(()));
        assert!(sweep.summary("probe").contains("probe::reader: 1 of 2 calls accepted"), "{}", sweep.summary("probe"));
    }
}
