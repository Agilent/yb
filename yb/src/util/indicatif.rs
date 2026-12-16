use console::Style;
use indicatif::{MultiProgress, ProgressBar};

use std::time::Duration;

pub trait IndicatifHelpers {
    fn with_steady_tick(self, duration: Duration) -> Self;
}

impl IndicatifHelpers for ProgressBar {
    fn with_steady_tick(self, duration: Duration) -> Self {
        self.enable_steady_tick(duration);
        self
    }
}

pub trait MultiProgressHelpers {
    fn note<S>(&self, s: S)
    where
        S: AsRef<str>;
    fn warn<S>(&self, s: S)
    where
        S: AsRef<str>;
    fn error<S>(&self, s: S)
    where
        S: AsRef<str>;
}

impl MultiProgressHelpers for MultiProgress {
    fn note<S>(&self, s: S)
    where
        S: AsRef<str>,
    {
        let header = Style::from_dotted_str("cyan.bold").apply_to("note");
        self.suspend(|| eprintln!("{}: {}", header, s.as_ref()));
    }

    fn warn<S>(&self, s: S)
    where
        S: AsRef<str>,
    {
        let header = Style::from_dotted_str("yellow.bold").apply_to("warning");
        self.suspend(|| eprintln!("{}: {}", header, s.as_ref()));
    }

    fn error<S>(&self, s: S)
    where
        S: AsRef<str>,
    {
        let header = Style::from_dotted_str("red.bold").apply_to("error");
        self.suspend(|| eprintln!("\n{}: {}\n", header, s.as_ref()));
    }
}
