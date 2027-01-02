//! Helpers shared by the release timing guards.

/// Timing checks that are measured again before they fail.
///
/// A neighbour on the shared cache, a migration between core types, or a frequency change can
/// move a ratio by 40 % for seconds, longer than one measurement. `run` repeats the whole round,
/// and a check fails only when it is over its limit in every round. A real slowdown is over the
/// limit in all of them. Every round must call `check` in the same order.
#[cfg(not(debug_assertions))]
pub struct TimingGuards {
    next: std::cell::Cell<usize>,
    over: std::cell::RefCell<std::collections::BTreeMap<usize, String>>,
}

#[cfg(not(debug_assertions))]
impl TimingGuards {
    const ROUNDS: usize = 5;
    const PAUSE: std::time::Duration = std::time::Duration::from_millis(250);

    pub fn run(mut round: impl FnMut(&Self)) {
        let mut failing: Option<std::collections::BTreeMap<usize, String>> = None;
        for number in 1..=Self::ROUNDS {
            let guards = Self {
                next: std::cell::Cell::new(0),
                over: std::cell::RefCell::default(),
            };
            round(&guards);
            let mut over = guards.over.into_inner();
            if let Some(previous) = &failing {
                over.retain(|check, _| previous.contains_key(check));
            }
            if over.is_empty() {
                return;
            }
            eprintln!("timing round {number}: over the limit: {over:#?}");
            failing = Some(over);
            if number < Self::ROUNDS {
                std::thread::sleep(Self::PAUSE);
            }
        }
        panic!(
            "over the limit in all {} rounds: {failing:#?}",
            Self::ROUNDS
        );
    }

    pub fn check(&self, within_limit: bool, message: std::fmt::Arguments<'_>) {
        let check = self.next.replace(self.next.get() + 1);
        if !within_limit {
            self.over.borrow_mut().insert(check, message.to_string());
        }
    }
}
