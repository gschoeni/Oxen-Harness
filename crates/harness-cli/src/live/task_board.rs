//! The pinned readout of background work: one quiet line per running task,
//! above the divider at the idle prompt *and* through every turn, so a
//! monitoring job never drops out of sight while the conversation goes on.
//!
//! Each line leads with a small animated track:
//!
//! ```text
//!   ◷ ━━━━━━╸───  check-in in 2m40s · waited 5m20s · python sweep.py status
//!   ⚙ ···•●•····  1h58m · python scripts/monitor.py … · 5 cosA=0.91
//! ```
//!
//! A check-in (a `sleep N && …` the shell tool runs detached) shows a clock
//! that ticks each second and a bar filling toward the moment it fires. Any
//! other command shows a dot gliding back and forth — alive, not busy. The
//! motion is derived from the wall clock, never from state, so the idle
//! prompt and the turn loop draw the same frame and a repaint at any moment
//! is correct. A terminal without decoration gets the same text, still.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use harness_tools::tasks::{BackgroundTasks, TaskSummary};

use crate::theme::Ui;
use crate::width::{fit, str_width};

/// How often the animation advances. Slow enough to read as a glide.
pub(crate) const FRAME: Duration = Duration::from_millis(160);

/// How often the task list itself is re-read (for new output lines and
/// tasks that ended); between reads the clocks extrapolate.
const RESNAPSHOT: Duration = Duration::from_secs(2);

/// The most running tasks listed one per line; the rest are counted.
const SHOWN: usize = 3;

/// Cells in each line's track (the bar or the glide).
const TRACK: usize = 10;

/// The clock a check-in shows, a quarter turn a second.
const CLOCK: [&str; 4] = ["◴", "◷", "◶", "◵"];

/// A snapshot of the background tasks and when it was taken, so a line drawn
/// later can advance the clocks without re-reading.
pub(crate) struct TaskBoard {
    tasks: Vec<TaskSummary>,
    taken: Instant,
}

impl TaskBoard {
    pub(crate) fn empty() -> Self {
        Self {
            tasks: Vec::new(),
            taken: Instant::now(),
        }
    }

    pub(crate) async fn read(tasks: Option<&BackgroundTasks>) -> Self {
        match tasks {
            Some(tasks) => Self {
                tasks: tasks.snapshot().await,
                taken: Instant::now(),
            },
            None => Self::empty(),
        }
    }

    /// Whether anything is running (and so the readout is showing).
    pub(crate) fn running(&self) -> bool {
        self.tasks.iter().any(|t| t.running)
    }

    /// Whether the snapshot is old enough to re-read.
    pub(crate) fn stale(&self, now: Instant) -> bool {
        self.running() && now.duration_since(self.taken) >= RESNAPSHOT
    }

    /// When the readout next needs drawing: the next animation frame when it
    /// animates, the next re-read when it doesn't, never when idle.
    pub(crate) fn due(&self, ui: &Ui, now: Instant) -> Option<Instant> {
        if !self.running() {
            None
        } else if ui.decorates() {
            Some(now + FRAME)
        } else {
            Some(self.taken + RESNAPSHOT)
        }
    }

    /// The readout as of `now`. `idle` adds the `/tasks` hint line — at the
    /// prompt, where the command can be typed; mid-turn the lines alone.
    pub(crate) fn lines(&self, ui: &Ui, cols: usize, now: Instant, idle: bool) -> Vec<String> {
        let since = now.duration_since(self.taken).as_secs();
        let frame = if ui.decorates() { frame_at(now) } else { 0 };
        render(ui, &self.tasks, cols, since, frame, idle)
    }
}

/// The animation frame for `now`, counted from the first call in the
/// process — shared by every surface that draws the readout.
fn frame_at(now: Instant) -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    let epoch = *EPOCH.get_or_init(|| now);
    (now.saturating_duration_since(epoch).as_millis() / FRAME.as_millis()) as u64
}

/// One line per running task, check-ins first (soonest first), then other
/// commands in start order. `since` is how many seconds have passed since
/// `tasks` was read; `frame` is the animation frame.
fn render(
    ui: &Ui,
    tasks: &[TaskSummary],
    cols: usize,
    since: u64,
    frame: u64,
    idle: bool,
) -> Vec<String> {
    let mut rows: Vec<(u64, String)> = tasks
        .iter()
        .filter(|t| t.running)
        .map(|task| {
            let elapsed = task.elapsed_secs + since;
            match harness_tools::shell::check_in_delay(&task.command) {
                Some(delay) => {
                    let total = delay.as_secs();
                    let left = total.saturating_sub(elapsed);
                    (left, check_in_line(ui, task, total, elapsed, cols))
                }
                None => (
                    u64::MAX / 2 + task.id,
                    running_line(ui, task, elapsed, frame, cols),
                ),
            }
        })
        .collect();
    if rows.is_empty() {
        return Vec::new();
    }
    rows.sort_by_key(|(key, _)| *key);
    let more = rows.len().saturating_sub(SHOWN);
    let mut lines: Vec<String> = rows.into_iter().take(SHOWN).map(|(_, l)| l).collect();
    let hint = match (more, idle) {
        (0, false) => None,
        (0, true) => Some("/tasks watch <n> follows one · /tasks kill <n> stops it".to_string()),
        (n, _) => Some(format!("+{n} more · /tasks to list them")),
    };
    if let Some(hint) = hint {
        lines.push(format!("    {}", ui.dim(&fit(&hint, text_width(cols)))));
    }
    lines
}

/// The columns left for a line's words after `  ◷ ` + the track + a gap,
/// keeping a one-column right margin.
fn text_width(cols: usize) -> usize {
    cols.saturating_sub(4 + TRACK + 2 + 1).max(12)
}

/// `◷ ━━━━━━╸───  check-in in 2m40s · waited 5m20s · what it runs`
fn check_in_line(ui: &Ui, task: &TaskSummary, total: u64, elapsed: u64, cols: usize) -> String {
    let clock = CLOCK[(elapsed % 4) as usize];
    let what = task
        .command
        .split_once("&&")
        .or_else(|| task.command.split_once(';'))
        .map(|(_, rest)| compact_command(rest))
        .filter(|w| !w.is_empty());
    let left = total.saturating_sub(elapsed);
    let mut text = if left == 0 {
        "checking in now".to_string()
    } else {
        format!(
            "check-in in {} · waited {}",
            short_duration(left),
            short_duration(elapsed.min(total))
        )
    };
    if let Some(what) = what {
        text.push_str(&format!(" · {what}"));
    }
    format!(
        "  {} {}  {}",
        ui.accent(clock),
        progress_bar(ui, elapsed, total),
        ui.dim(&fit(&text, text_width(cols)))
    )
}

/// `⚙ ···•●•····  1h58m · the command · what it last printed`
fn running_line(ui: &Ui, task: &TaskSummary, elapsed: u64, frame: u64, cols: usize) -> String {
    let width = text_width(cols);
    let clock = short_duration(elapsed);
    let last = task.last_line.trim();
    // The command names the task; its last output is the news. Give the
    // command at most half the room when there's output to show.
    let room = width.saturating_sub(str_width(&clock) + 3);
    let command_cap = if last.is_empty() {
        room
    } else {
        (room / 2).max(16)
    };
    let command = fit(&compact_command(&task.command), command_cap);
    let mut text = format!("{clock} · {command}");
    if !last.is_empty() {
        text.push_str(&format!(" · {last}"));
    }
    // Stagger each task's glide so two of them never move in lockstep.
    format!(
        "  {} {}  {}",
        ui.dim("⚙"),
        glide(ui, frame + task.id * 5),
        ui.dim(&fit(&text, width))
    )
}

/// A bar filling toward a check-in, at half-cell resolution: `━━━━╸─────`.
fn progress_bar(ui: &Ui, elapsed: u64, total: u64) -> String {
    let halves = if total == 0 {
        TRACK * 2
    } else {
        ((elapsed.min(total) as f64 / total as f64) * (TRACK * 2) as f64).round() as usize
    };
    let full = halves / 2;
    let half = if halves % 2 == 1 { "╸" } else { "" };
    let rest = TRACK - full - half.len().min(1);
    format!(
        "{}{}",
        ui.accent(&format!("{}{half}", "━".repeat(full))),
        ui.dim(&"─".repeat(rest))
    )
}

/// A dot gliding back and forth along a dotted track, with a soft trail on
/// either side: `···•●•····`.
fn glide(ui: &Ui, frame: u64) -> String {
    let period = (TRACK as u64 - 1) * 2;
    let step = frame % period;
    let head = if step < TRACK as u64 {
        step
    } else {
        period - step
    } as usize;
    (0..TRACK)
        .map(|i| match i.abs_diff(head) {
            0 => ui.accent("●"),
            1 => ui.dim("•"),
            _ => ui.dim("·"),
        })
        .collect()
}

/// A command as a person would name it: leading `VAR=value` assignments
/// dropped and the program shown by its file name, so
/// `PYTHONPATH=.:src .venv/bin/python scripts/x.py` reads
/// `python scripts/x.py`.
fn compact_command(command: &str) -> String {
    let mut words = command
        .split_whitespace()
        .skip_while(|w| {
            w.split_once('=').is_some_and(|(name, _)| {
                !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            })
        })
        .peekable();
    let Some(program) = words.next() else {
        return String::new();
    };
    let program = program.rsplit('/').next().unwrap_or(program);
    std::iter::once(program)
        .chain(words)
        .collect::<Vec<_>>()
        .join(" ")
}

/// `90` → `1m30s`, `3600` → `1h`, `45` → `45s`.
pub(crate) fn short_duration(secs: u64) -> String {
    match (secs / 3600, (secs % 3600) / 60, secs % 60) {
        (0, 0, s) => format!("{s}s"),
        (0, m, 0) => format!("{m}m"),
        (0, m, s) => format!("{m}m{s}s"),
        (h, 0, _) => format!("{h}h"),
        (h, m, _) => format!("{h}h{m}m"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(id: u64, command: &str, elapsed_secs: u64, last_line: &str) -> TaskSummary {
        TaskSummary {
            id,
            command: command.into(),
            running: true,
            exit_code: None,
            killed: false,
            elapsed_secs,
            last_line: last_line.into(),
        }
    }

    #[test]
    fn check_ins_lead_with_their_countdown_and_how_long_they_have_waited() {
        let ui = Ui::plain();
        let lines = render(
            &ui,
            &[
                task(1, "npm run dev", 330, "Listening on :3000"),
                task(2, "sleep 1200 && python sweep.py status", 344, ""),
                task(3, "sleep 90; curl localhost:3000/health", 30, ""),
            ],
            140,
            0,
            0,
            true,
        );
        assert_eq!(lines.len(), 4, "{lines:#?}");
        assert!(
            lines[0].contains("check-in in 1m · waited 30s · curl localhost:3000/health"),
            "{lines:#?}"
        );
        assert!(lines[1].contains("check-in in 14m16s · waited 5m44s · python sweep.py status"));
        assert!(lines[2].contains("5m30s · npm run dev · Listening on :3000"));
        assert!(lines[3].contains("/tasks watch <n>"));
    }

    #[test]
    fn the_bar_fills_toward_the_check_in() {
        let ui = Ui::plain();
        assert_eq!(progress_bar(&ui, 0, 600), "──────────");
        assert_eq!(progress_bar(&ui, 300, 600), "━━━━━─────");
        assert_eq!(progress_bar(&ui, 330, 600), "━━━━━╸────");
        assert_eq!(progress_bar(&ui, 900, 600), "━━━━━━━━━━");
        for elapsed in 0..=600 {
            assert_eq!(str_width(&progress_bar(&ui, elapsed, 600)), TRACK);
        }
    }

    #[test]
    fn the_glide_bounces_end_to_end() {
        let ui = Ui::plain();
        let heads: Vec<usize> = (0..20)
            .map(|f| glide(&ui, f).chars().position(|c| c == '●').unwrap())
            .collect();
        assert_eq!(heads[..10], [0, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
        assert_eq!(heads[10..], [8, 7, 6, 5, 4, 3, 2, 1, 0, 1]);
        assert_eq!(glide(&ui, 3), "··•●•·····");
    }

    #[test]
    fn clocks_advance_between_reads() {
        let ui = Ui::plain();
        let tasks = [task(1, "sleep 600 && make check", 100, "")];
        let now = render(&ui, &tasks, 120, 0, 0, false);
        let later = render(&ui, &tasks, 120, 60, 0, false);
        assert!(now[0].contains("check-in in 8m20s"), "{now:?}");
        assert!(
            later[0].contains("check-in in 7m20s · waited 2m40s"),
            "{later:?}"
        );
        let fired = render(&ui, &tasks, 120, 600, 0, false);
        assert!(fired[0].contains("checking in now"));
    }

    #[test]
    fn mid_turn_the_readout_drops_the_hint_but_still_counts_extras() {
        let ui = Ui::plain();
        let one = render(&ui, &[task(1, "make", 5, "")], 80, 0, 0, false);
        assert_eq!(one.len(), 1);
        let many: Vec<_> = (0..5).map(|i| task(i, "make", i, "")).collect();
        let lines = render(&ui, &many, 80, 0, 0, false);
        assert_eq!(lines.len(), 4);
        assert!(lines[3].contains("+2 more"));
    }

    #[test]
    fn finished_tasks_leave_no_readout() {
        let ui = Ui::plain();
        let mut done = task(1, "cargo build", 9, "");
        done.running = false;
        assert!(render(&ui, &[done], 80, 0, 0, true).is_empty());
    }

    #[test]
    fn a_long_command_keeps_room_for_its_latest_output_and_fits() {
        let ui = Ui::plain();
        let long = task(
            1,
            "PYTHONPATH=.:src .venv/bin/python scripts/monitor_training_sweep.py \
             experiments/runs/exp3b_controls_v3_overfit_20261203_161052_manifest.json --interval 120",
            7080,
            "5 cosA=0.912 step 4200/9000",
        );
        for cols in [60usize, 100, 200] {
            let lines = render(&ui, std::slice::from_ref(&long), cols, 0, 0, true);
            for line in &lines {
                assert!(str_width(line) < cols, "{cols}: {line:?}");
            }
            assert!(lines[0].contains("1h58m · python scripts/m"), "{lines:?}");
            if cols >= 100 {
                assert!(lines[0].contains("5 cosA=0.912"), "{cols}: {lines:?}");
            }
        }
    }

    #[test]
    fn commands_read_by_their_program_name() {
        assert_eq!(
            compact_command("PYTHONPATH=.:src FOO_1=x .venv/bin/python a.py --n=3"),
            "python a.py --n=3"
        );
        assert_eq!(compact_command("  cargo test  "), "cargo test");
        assert_eq!(compact_command(""), "");
    }

    #[test]
    fn durations_read_short() {
        assert_eq!(short_duration(45), "45s");
        assert_eq!(short_duration(90), "1m30s");
        assert_eq!(short_duration(600), "10m");
        assert_eq!(short_duration(3600), "1h");
        assert_eq!(short_duration(5400), "1h30m");
    }
}
