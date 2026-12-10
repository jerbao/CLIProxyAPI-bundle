use std::time::Duration;

/// A manual refresh within this time after the last sweep ended serves that sweep's snapshot.
pub const MANUAL_MIN_AGE: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Begin {
    Start,
    Join,
    Fresh,
}

/// Decides whether a sweep request starts a sweep, joins the running one or reuses a fresh result.
/// Times are offsets from any fixed origin, so tests drive the clock.
#[derive(Debug, Default)]
pub struct Gate {
    running: bool,
    finished: Option<Duration>,
}

impl Gate {
    pub const fn new() -> Self {
        Self {
            running: false,
            finished: None,
        }
    }

    pub fn begin(&mut self, now: Duration) -> Begin {
        if self.running {
            return Begin::Join;
        }
        if self
            .finished
            .is_some_and(|end| now.saturating_sub(end) < MANUAL_MIN_AGE)
        {
            return Begin::Fresh;
        }
        self.running = true;
        Begin::Start
    }

    /// A scheduled sweep ignores a recent end, which may belong to the other loop's family.
    pub fn begin_scheduled(&mut self) -> Begin {
        if self.running {
            return Begin::Join;
        }
        self.running = true;
        Begin::Start
    }

    pub fn finish(&mut self, now: Duration) {
        self.running = false;
        self.finished = Some(now);
    }

    pub fn running(&self) -> bool {
        self.running
    }
}
