//! The live progress line of `cp` on stderr, such as
//! `Uploading 3 of 12 · 68.7 MB of 120 MB · 57% · 12.3 MB/s`.
//!
//! It shows only when stderr is a terminal and neither `--quiet` nor `--json` is given, first
//! once the copy has run for [`DELAY`], then at most every [`INTERVAL`], as one line that each
//! draw rewrites. [`Line::clear`] erases it before anything else writes to the terminal.
use super::backend::{Phase, Progress};
use crate::contract::{CopyDirection, Mode};
use spaceterm::byte_count::{format_bytes, format_rate};
use std::io::Write;
use std::time::{Duration, Instant};

/// How long a copy runs before its progress shows.
pub const DELAY: Duration = Duration::from_millis(500);
/// The shortest time between two draws.
pub const INTERVAL: Duration = Duration::from_millis(100);

/// Whether the line may show at all.
pub fn enabled(stderr_terminal: bool, mode: Mode) -> bool {
    stderr_terminal && !mode.quiet && !mode.json
}

pub struct Line<W: Write> {
    out: W,
    enabled: bool,
    verb: &'static str,
    started: Instant,
    drawn: Option<Instant>,
    visible: bool,
}

impl<W: Write> Line<W> {
    /// A line for a copy that started at `started`.
    pub fn new(out: W, enabled: bool, direction: CopyDirection, started: Instant) -> Self {
        Self {
            out,
            enabled,
            verb: match direction {
                CopyDirection::Upload => "Uploading",
                CopyDirection::Download => "Downloading",
            },
            started,
            drawn: None,
            visible: false,
        }
    }

    /// Draws `progress` if the line is due at `now`.
    pub fn update(&mut self, now: Instant, progress: &Progress) {
        if !self.enabled
            || now.saturating_duration_since(self.started) < DELAY
            || self
                .drawn
                .is_some_and(|drawn| now.saturating_duration_since(drawn) < INTERVAL)
        {
            return;
        }
        let text = describe(self.verb, progress);
        let _ = write!(self.out, "\r{text}\x1b[K").and_then(|()| self.out.flush());
        self.drawn = Some(now);
        self.visible = true;
    }

    /// Erases the line, if it shows.
    pub fn clear(&mut self) {
        if self.visible {
            let _ = self
                .out
                .write_all(b"\r\x1b[K")
                .and_then(|()| self.out.flush());
            self.visible = false;
        }
    }
}

fn describe(verb: &str, progress: &Progress) -> String {
    let total = format_bytes(progress.total_bytes);
    match progress.phase {
        Phase::Preparing => format!(
            "Preparing \u{b7} {} of {total}",
            format_bytes(progress.bytes)
        ),
        Phase::Verifying => format!("Verifying \u{b7} {total}"),
        Phase::Finishing => format!("Finishing \u{b7} {total}"),
        Phase::Transferring => {
            let item = (progress.done_items + 1).min(progress.total_items);
            let percent = if progress.total_bytes == 0 {
                100
            } else {
                (u128::from(progress.bytes) * 100 / u128::from(progress.total_bytes)).min(100)
            };
            let mut text = format!(
                "{verb} {item} of {} \u{b7} {} of {total} \u{b7} {percent}%",
                progress.total_items,
                format_bytes(progress.bytes),
            );
            if progress.rate > 0 {
                text.push_str(&format!(" \u{b7} {}", format_rate(progress.rate)));
            }
            text
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn progress(bytes: u64, phase: Phase) -> Progress {
        Progress {
            done_items: 2,
            total_items: 12,
            bytes,
            total_bytes: 120_000_000,
            rate: 12_300_000,
            phase,
        }
    }

    #[test]
    fn the_line_waits_half_a_second_then_redraws_at_most_ten_times_a_second() {
        let started = Instant::now();
        let at = |ms| started + Duration::from_millis(ms);
        let mut line = Line::new(Vec::new(), true, CopyDirection::Upload, started);
        line.update(at(499), &progress(1, Phase::Transferring));
        assert!(line.out.is_empty(), "nothing shows before 500 ms");
        line.update(at(500), &progress(68_700_000, Phase::Transferring));
        line.update(at(599), &progress(68_800_000, Phase::Transferring));
        line.update(at(600), &progress(120_000_000, Phase::Verifying));
        line.clear();
        line.clear();
        assert_eq!(
            String::from_utf8(line.out).unwrap(),
            "\rUploading 3 of 12 \u{b7} 68.7 MB of 120 MB \u{b7} 57% \u{b7} 12.3 MB/s\x1b[K\
             \rVerifying \u{b7} 120 MB\x1b[K\
             \r\x1b[K"
        );
    }

    #[test]
    fn quiet_json_and_a_redirected_stderr_show_nothing() {
        let shown = |terminal, mode| enabled(terminal, mode);
        assert!(shown(true, Mode::default()));
        assert!(!shown(false, Mode::default()));
        assert!(!shown(
            true,
            Mode {
                quiet: true,
                ..Mode::default()
            }
        ));
        assert!(!shown(
            true,
            Mode {
                json: true,
                ..Mode::default()
            }
        ));
        let started = Instant::now();
        let mut line = Line::new(Vec::new(), false, CopyDirection::Download, started);
        line.update(
            started + Duration::from_secs(5),
            &progress(1, Phase::Transferring),
        );
        line.clear();
        assert!(line.out.is_empty());
    }
}
