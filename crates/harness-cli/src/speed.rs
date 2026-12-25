//! The `⚡ tok/s` readout on the pinned meter: how fast the model is
//! generating right now, and how fast its last call ran.
//!
//! The agent reports cumulative readings per model call (see
//! [`harness_agent::throughput`]); the figure is the call's decode rate.

use harness_agent::Throughput;

use crate::theme::Ui;

/// The speed state the meter renders; lives across turns so an idle prompt
/// still says how fast the last call ran.
#[derive(Debug, Default)]
pub(crate) struct SpeedGauge {
    latest: Option<Throughput>,
}

impl SpeedGauge {
    /// A gauge showing one finished call's reading.
    pub(crate) fn settled(reading: &Throughput) -> Self {
        Self {
            latest: Some(reading.clone()),
        }
    }

    /// Fold in one reading from the agent.
    pub(crate) fn record(&mut self, reading: &Throughput) {
        // A reading with no rate — a new call's first token, or a whole call
        // too short to time — keeps the last figure on screen rather than
        // blanking the readout (see `Throughput::supersedes`).
        if reading.supersedes(self.latest.as_ref()) {
            self.latest = Some(reading.clone());
        }
    }

    /// The meter segment as `(plain, styled)`, or `None` before any model
    /// call has generated enough to time.
    pub(crate) fn segment(&self, ui: &Ui) -> Option<(String, String)> {
        let latest = self.latest.as_ref()?;
        let rate = format_rate(latest.tokens_per_sec()?);
        // A reply that arrived in one burst is timed over the whole call;
        // say so, so it isn't read as decode speed.
        let overall = if latest.done && latest.rate_is_overall() {
            " overall"
        } else {
            ""
        };
        let figure = format!("{rate} tok/s");
        let plain = format!("⚡ {figure}{overall}");
        // The accent marks a reply streaming now.
        let styled = if latest.done {
            format!("{} {}{}", ui.dim("⚡"), ui.cream(&figure), ui.dim(overall))
        } else {
            format!("{} {}", ui.accent("⚡"), ui.accent(&figure))
        };
        Some((plain, styled))
    }
}

/// A rate at the precision a glance needs: one decimal below 100, whole
/// numbers above.
fn format_rate(rate: f64) -> String {
    if rate < 100.0 {
        format!("{rate:.1}")
    } else {
        format!("{rate:.0}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reading(tokens: usize, decode_ms: u64, done: bool) -> Throughput {
        Throughput {
            model: "m".into(),
            output_tokens: tokens,
            decode_ms,
            ttft_ms: 800,
            exact: done,
            done,
        }
    }

    fn plain(gauge: &SpeedGauge) -> Option<String> {
        gauge.segment(&Ui::plain()).map(|(plain, _)| plain)
    }

    #[test]
    fn nothing_shows_until_a_rate_exists() {
        let mut gauge = SpeedGauge::default();
        assert_eq!(plain(&gauge), None);
        gauge.record(&reading(1, 0, false));
        assert_eq!(plain(&gauge), None);
    }

    #[test]
    fn a_streaming_call_shows_its_rate() {
        let mut gauge = SpeedGauge::default();
        gauge.record(&reading(10, 500, false));
        gauge.record(&reading(30, 1000, false));
        gauge.record(&reading(40, 1500, false));
        assert_eq!(plain(&gauge).as_deref(), Some("⚡ 26.7 tok/s"));
    }

    #[test]
    fn a_finished_call_settles_on_its_exact_rate() {
        let mut gauge = SpeedGauge::default();
        gauge.record(&reading(30, 1000, false));
        gauge.record(&reading(446, 10_000, true));
        assert_eq!(plain(&gauge).as_deref(), Some("⚡ 44.6 tok/s"));
        // The next call's first token (no rate yet) keeps the last figure up.
        gauge.record(&reading(1, 0, false));
        assert_eq!(plain(&gauge).as_deref(), Some("⚡ 44.6 tok/s"));
    }

    #[test]
    fn a_call_too_short_to_time_keeps_the_last_figure_up() {
        let mut gauge = SpeedGauge::default();
        gauge.record(&reading(446, 10_000, true));
        // A quick tool call: done in 200ms, below the rate window.
        gauge.record(&reading(12, 200, true));
        assert_eq!(plain(&gauge).as_deref(), Some("⚡ 44.6 tok/s"));
    }

    #[test]
    fn a_burst_reply_reads_as_an_overall_rate() {
        let mut gauge = SpeedGauge::default();
        let burst = Throughput {
            ttft_ms: 53_000,
            ..reading(106, 0, true)
        };
        gauge.record(&burst);
        assert_eq!(plain(&gauge).as_deref(), Some("⚡ 2.0 tok/s overall"));
    }

    #[test]
    fn fast_rates_drop_the_decimal() {
        assert_eq!(format_rate(212.4), "212");
        assert_eq!(format_rate(8.44), "8.4");
    }
}
