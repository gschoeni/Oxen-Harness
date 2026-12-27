//! Condensing the output of well-known commands before the model reads it.
//!
//! A passing `cargo test` prints a line per test, a build prints a line per
//! crate compiled, `git push` prints a progress counter per phase. None of it
//! tells the model anything the summary line doesn't, and every line is paid
//! for on this call and, from the cache, on every later call in the session.
//! This drops lines that are provably noise for the command that produced
//! them and keeps everything else verbatim.
//!
//! The rules are deliberately narrow:
//! - only commands it recognizes, and only the last command of a `&&` chain;
//! - never a piped command (the model already chose its own filter);
//! - never a line that mentions an error, a warning, a failure or a panic;
//! - never output too small to matter.
//!
//! The caller keeps the original recoverable and says how to get it back.

/// Output shorter than this is returned as is: the saving would be small and
/// exact output is easier to reason about.
const MIN_INPUT_CHARS: usize = 2_000;
/// Condensing that saves less than this share of the output isn't worth the
/// note it adds.
const MIN_SAVED_PERCENT: usize = 15;

/// The command families this knows how to condense.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Family {
    CargoBuild,
    CargoTest,
    Nextest,
    Pytest,
    JsTest,
    PackageInstall,
    GitTransfer,
    Make,
}

/// The condensed streams, and how many lines were dropped from them.
#[derive(Debug, PartialEq, Eq)]
pub struct Condensed {
    pub stdout: String,
    pub stderr: String,
    pub dropped_lines: usize,
}

/// Condense `command`'s output, or `None` when it isn't a command this
/// recognizes or condensing wouldn't save enough to be worth it.
pub fn condense(command: &str, stdout: &str, stderr: &str) -> Option<Condensed> {
    if stdout.len() + stderr.len() < MIN_INPUT_CHARS {
        return None;
    }
    let family = family_of(command)?;
    let (out, out_dropped) = condense_stream(family, Stream::Stdout, stdout);
    let (err, err_dropped) = condense_stream(family, Stream::Stderr, stderr);
    let before = stdout.len() + stderr.len();
    let after = out.len() + err.len();
    if before.saturating_sub(after) * 100 < before * MIN_SAVED_PERCENT {
        return None;
    }
    Some(Condensed {
        stdout: out,
        stderr: err,
        dropped_lines: out_dropped + err_dropped,
    })
}

/// Which family the last command of `command` belongs to.
fn family_of(command: &str) -> Option<Family> {
    if has_pipe(command) {
        return None;
    }
    // Output of a chain mixes every command's; condense only when the one
    // command that produced it is known (a leading `cd` prints nothing).
    let parts: Vec<&str> = command
        .split(['\n', ';'])
        .flat_map(|part| part.split("&&"))
        .flat_map(|part| part.split("||"))
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    let (last, before) = parts.split_last()?;
    if !before.iter().all(|part| part.starts_with("cd ")) {
        return None;
    }
    let (program, args) = invocation(last)?;
    family(program, &args)
}

fn invocation(command: &str) -> Option<(&str, Vec<&str>)> {
    let mut words = command.split_whitespace().skip_while(|w| {
        is_env_assignment(w) || matches!(w, &"env" | &"time" | &"command" | &"exec")
    });
    let mut program = basename(words.next()?);
    // Runners that put the real program after them.
    let mut rest: Vec<&str> = words.collect();
    loop {
        match (program, rest.first().copied()) {
            ("npx" | "bunx" | "pnpx", Some(next)) => {
                program = basename(next);
                rest.remove(0);
            }
            ("uv" | "poetry" | "pdm" | "pipenv", Some("run")) | ("pnpm" | "yarn", Some("exec"))
                if rest.len() > 1 =>
            {
                program = basename(rest[1]);
                rest.drain(..2);
            }
            ("python" | "python3", Some("-m")) if rest.len() > 1 => {
                program = rest[1];
                rest.drain(..2);
            }
            _ => break,
        }
    }
    Some((program, rest))
}

fn family(program: &str, rest: &[&str]) -> Option<Family> {
    let sub = rest
        .iter()
        .copied()
        .find(|w| !w.starts_with('-') && !w.starts_with('+'));
    match (program, sub) {
        ("cargo", Some("test" | "t" | "bench")) => Some(Family::CargoTest),
        ("cargo", Some("nextest")) => Some(Family::Nextest),
        (
            "cargo",
            Some("build" | "b" | "check" | "c" | "clippy" | "doc" | "run" | "r" | "install"),
        ) => Some(Family::CargoBuild),
        ("pytest" | "py.test", _) => Some(Family::Pytest),
        ("jest" | "vitest", _) => Some(Family::JsTest),
        ("npm" | "pnpm" | "yarn" | "bun", Some("test" | "t")) => Some(Family::JsTest),
        ("npm" | "pnpm" | "yarn" | "bun", Some("run"))
            if rest.iter().any(|w| w.contains("test")) =>
        {
            Some(Family::JsTest)
        }
        ("npm" | "pnpm" | "yarn" | "bun", Some("install" | "i" | "ci" | "add")) => {
            Some(Family::PackageInstall)
        }
        ("yarn", None) => Some(Family::PackageInstall),
        ("pip" | "pip3" | "uv", Some("install" | "sync" | "add")) => Some(Family::PackageInstall),
        ("git", Some("push" | "pull" | "fetch" | "clone")) => Some(Family::GitTransfer),
        ("make" | "gmake", _) => Some(Family::Make),
        _ => None,
    }
}

fn test_runner(command: &str) -> bool {
    let mut words = command.split_whitespace();
    matches!(
        (words.next(), words.next()),
        (Some("go" | "deno"), Some("test"))
    ) || matches!(
        family_of(command),
        Some(Family::CargoTest | Family::Nextest | Family::Pytest | Family::JsTest | Family::Make)
    )
}

/// Only attribute a nonzero status to a check when the runner is known.
/// A successful filter alone cannot establish that its input passed.
pub fn test_outcome(command: &str, result: &str) -> Option<bool> {
    let status = result.lines().next()?.strip_prefix("exit_code: ")?;
    if piped_test_failure(command, result, "") {
        return Some(false);
    }
    if has_pipe(command) || !test_runner(command) {
        return None;
    }
    match status {
        "timeout" | "signal" => Some(false),
        _ => status.parse::<i32>().ok().map(|code| code == 0),
    }
}

// Only a real pipeline should trigger the warning. Quoted regexes, scripts
// printed as data and heredocs can all contain convincing lookalikes.
fn has_piped_check(command: &str) -> bool {
    let mut parser = tree_sitter::Parser::new();
    if parser
        .set_language(&tree_sitter_bash::LANGUAGE.into())
        .is_err()
    {
        return false;
    }
    let Some(tree) = parser.parse(command, None) else {
        return false;
    };
    let mut cursor = tree.walk();
    loop {
        let node = cursor.node();
        if node.kind() == "pipeline"
            && node.named_child(0).is_some_and(|producer| {
                // Bash can attach a redirection to an entire list, as in
                // `cd src && pytest 2>&1 | tail`. Only the last command feeds the pipe.
                let mut cmd = producer;
                loop {
                    let child = match cmd.kind() {
                        "redirected_statement" => cmd.child_by_field_name("body"),
                        "list" => cmd.named_child(cmd.named_child_count().saturating_sub(1)),
                        "command" => {
                            return command.get(cmd.byte_range()).is_some_and(check_producer)
                        }
                        _ => return false,
                    };
                    let Some(next) = child else { return false };
                    cmd = next;
                }
            })
        {
            return true;
        }
        if !cursor.goto_first_child() {
            while !cursor.goto_next_sibling() {
                if !cursor.goto_parent() {
                    return false;
                }
            }
        }
    }
}

fn check_producer(command: &str) -> bool {
    let Some((mut program, mut args)) = invocation(command) else {
        return false;
    };
    if program == "timeout" && args.len() >= 2 {
        program = basename(args[1]);
        args.drain(..2);
        if matches!(program, "python" | "python3") && args.starts_with(&["-m", "pytest"]) {
            return true;
        }
    }
    matches!(
        (program, args.as_slice()),
        ("go" | "deno", ["test", ..])
            | ("go", ["build", ..])
            | ("tsc", _)
            | (
                "npm" | "pnpm" | "yarn" | "bun",
                ["build", ..] | ["run", "build", ..]
            )
    ) || matches!(
        family(program, &args),
        Some(
            Family::CargoTest
                | Family::Nextest
                | Family::Pytest
                | Family::JsTest
                | Family::Make
                | Family::CargoBuild
        )
    )
}

/// A filter can exit successfully even when the producer failed.
pub(super) fn piped_test_failure(command: &str, stdout: &str, stderr: &str) -> bool {
    if !has_pipe(command) {
        return false;
    }
    stdout.lines().chain(stderr.lines()).any(|raw| {
        let line = strip_ansi(raw);
        let line = line.trim();
        line.starts_with("FAIL ")
            || line.starts_with("FAIL\t")
            || line.starts_with("FAILED ")
            || line.starts_with("--- FAIL:")
            || line.starts_with("test result: FAILED")
            || line.starts_with("error: could not compile ")
            || line.starts_with("error[E") && line.contains("]:")
            || line.split_once("error TS").is_some_and(|(_, tail)| {
                tail.split_once(':')
                    .is_some_and(|(n, _)| n.parse::<u32>().is_ok())
            })
            || line.split_once(" failed").is_some_and(|(before, _)| {
                before
                    .split_whitespace()
                    .next_back()
                    .is_some_and(|count| count.parse::<u64>().is_ok_and(|n| n > 0))
            })
    }) && has_piped_check(command)
}

/// Whether `command` pipes one command into another (`||` is not a pipe).
fn has_pipe(command: &str) -> bool {
    let bytes = command.as_bytes();
    bytes.iter().enumerate().any(|(i, &b)| {
        b == b'|' && bytes.get(i + 1) != Some(&b'|') && (i == 0 || bytes[i - 1] != b'|')
    })
}

fn is_env_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

fn basename(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

/// A line any filter must keep: it reports something that went wrong.
fn is_signal(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    [
        "error",
        "warning",
        "fail",
        "panic",
        "exception",
        "traceback",
        "denied",
        "fatal",
        "rejected",
        "conflict",
        "abort",
    ]
    .iter()
    .any(|w| lower.contains(w))
}

/// Which stream a line came from. Cargo writes its own progress to stderr
/// and leaves stdout to the program (`cargo run`) or the test harness, so
/// its progress rules never touch stdout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stream {
    Stdout,
    Stderr,
}

/// Condense one stream, returning it and how many lines were dropped.
fn condense_stream(family: Family, stream: Stream, text: &str) -> (String, usize) {
    let mut kept: Vec<String> = Vec::new();
    let mut dropped = 0;
    let mut passed_summaries = SummaryTally::default();
    // Where the merged passing summary goes: where the first one was, so a
    // failing run still ends on its failure summary.
    let mut summary_at = None;
    // Consecutive repeats of the last kept line, folded into a count.
    let mut repeats = 0usize;
    for raw in text.lines() {
        // A progress meter redraws with `\r`; only its final state matters.
        let line = raw.rsplit('\r').next().unwrap_or(raw);
        let line = strip_ansi(line);
        if family == Family::CargoTest && stream == Stream::Stdout {
            if let Some(tally) = passed_summary(&line) {
                passed_summaries.add(tally);
                summary_at.get_or_insert(kept.len());
                dropped += 1;
                continue;
            }
        }
        if !is_signal(&line) && is_noise(family, stream, &line) {
            dropped += 1;
            continue;
        }
        if kept.last().is_some_and(|prev| *prev == line) && !line.trim().is_empty() {
            repeats += 1;
            dropped += 1;
            continue;
        }
        flush_repeats(&mut kept, &mut repeats, &mut dropped);
        kept.push(line);
    }
    flush_repeats(&mut kept, &mut repeats, &mut dropped);
    if let (Some(summary), Some(at)) = (passed_summaries.line(), summary_at) {
        // One line stands in for the per-binary summaries it replaced.
        kept.insert(at, summary);
        dropped -= 1;
    }
    // Blank runs left behind by dropped lines.
    let mut out = String::with_capacity(text.len() / 2);
    let mut blank = false;
    for line in &kept {
        let is_blank = line.trim().is_empty();
        if is_blank && blank {
            continue;
        }
        blank = is_blank;
        out.push_str(line);
        out.push('\n');
    }
    if !text.ends_with('\n') {
        out.pop();
    }
    (out, dropped)
}

/// After a run of repeats of the last kept line, say how many were folded
/// into it (one repeat isn't worth a note).
fn flush_repeats(kept: &mut Vec<String>, repeats: &mut usize, dropped: &mut usize) {
    match *repeats {
        0 => {}
        1 => {
            if let Some(last) = kept.last().cloned() {
                kept.push(last);
                *dropped -= 1;
            }
        }
        n => kept.push(format!("[the line above repeated {n} more times]")),
    }
    *repeats = 0;
}

/// Whether `line` is noise for `family` on `stream`. Only called on lines
/// that carry no error signal.
fn is_noise(family: Family, stream: Stream, line: &str) -> bool {
    let t = line.trim_start();
    match family {
        Family::CargoBuild | Family::CargoTest | Family::Nextest => {
            (stream == Stream::Stderr && cargo_progress(t))
                || match family {
                    Family::CargoTest if stream == Stream::Stdout => {
                        (t.starts_with("test ") && t.ends_with(" ... ok"))
                            || (t.starts_with("test ") && t.ends_with(" ... ignored"))
                            || t.starts_with("running ")
                            || t.starts_with("Running ")
                            || t.starts_with("Doc-tests ")
                    }
                    Family::Nextest => {
                        t.starts_with("PASS [")
                            || t.starts_with("START ")
                            || t.starts_with("SKIP [")
                            || t.starts_with("Starting ")
                    }
                    _ => false,
                }
        }
        Family::Pytest => {
            // `tests/test_x.py ....s..   [ 40%]`: a file of passing dots.
            let progress = t.trim_end().ends_with("%]")
                && t.split_whitespace()
                    .nth(1)
                    .is_some_and(|marks| marks.chars().all(|c| matches!(c, '.' | 's' | 'x')));
            progress || t.ends_with(" PASSED") || t.contains(" PASSED ")
        }
        Family::JsTest => {
            t.starts_with('✓')
                || t.starts_with("√")
                || t.starts_with("PASS ")
                || t.starts_with("✔")
                || t.starts_with("RUN ")
        }
        Family::PackageInstall => {
            [
                "Collecting ",
                "Downloading ",
                "Using cached ",
                "Requirement already satisfied",
                "Obtaining ",
                "Preparing metadata",
                "Building wheel",
                "Created wheel",
                "Stored in directory",
                "Resolved ",
                "Prepared ",
                "Downloaded ",
                "Progress: ",
                "npm notice",
                "npm http",
                "Packages: +",
                "Already up to date",
                "info fetching",
                "[1/4]",
                "[2/4]",
                "[3/4]",
            ]
            .iter()
            .any(|p| t.starts_with(p))
                || t.chars().all(|c| matches!(c, '+' | '-' | ' '))
        }
        Family::GitTransfer => {
            let body = t.strip_prefix("remote: ").unwrap_or(t);
            [
                "Enumerating objects",
                "Counting objects",
                "Compressing objects",
                "Writing objects",
                "Receiving objects",
                "Resolving deltas",
                "Delta compression",
                "Total ",
                "Unpacking objects",
                "Updating files",
            ]
            .iter()
            .any(|p| body.starts_with(p))
        }
        Family::Make => t.contains("Entering directory") || t.contains("Leaving directory"),
    }
}

/// Cargo's own progress lines, shared by build and test runs.
fn cargo_progress(t: &str) -> bool {
    [
        "Compiling ",
        "Checking ",
        "Documenting ",
        "Downloading ",
        "Downloaded ",
        "Updating ",
        "Locking ",
        "Adding ",
        "Fresh ",
        "Blocking waiting for file lock",
        "Building [",
        "Fetch [",
        "Installing ",
        "Installed ",
        "Replacing ",
        "Replaced ",
    ]
    .iter()
    .any(|p| t.starts_with(p))
}

/// Passed/ignored/measured/filtered counts from one passing
/// `test result: ok. …` line.
#[derive(Default)]
struct SummaryTally {
    binaries: usize,
    passed: usize,
    ignored: usize,
    filtered: usize,
}

impl SummaryTally {
    fn add(&mut self, other: SummaryTally) {
        self.binaries += other.binaries;
        self.passed += other.passed;
        self.ignored += other.ignored;
        self.filtered += other.filtered;
    }

    /// One line in place of a passing summary per test binary.
    fn line(&self) -> Option<String> {
        (self.binaries > 0).then(|| {
            format!(
                "test result: ok. {} passed; 0 failed; {} ignored; {} filtered out (across {} test binaries)",
                self.passed, self.ignored, self.filtered, self.binaries
            )
        })
    }
}

/// The counts of a `test result: ok.` line, or `None` for any other line
/// (including a failing summary, which is always kept).
fn passed_summary(line: &str) -> Option<SummaryTally> {
    let rest = line.trim_start().strip_prefix("test result: ok.")?;
    let mut tally = SummaryTally {
        binaries: 1,
        ..SummaryTally::default()
    };
    for part in rest.split(';') {
        let mut words = part.split_whitespace();
        let (Some(n), Some(what)) = (words.next(), words.next()) else {
            continue;
        };
        let Ok(n) = n.parse::<usize>() else { continue };
        match what {
            "passed" => tally.passed = n,
            "failed" if n > 0 => return None,
            "ignored" => tally.ignored = n,
            "filtered" => tally.filtered = n,
            _ => {}
        }
    }
    Some(tally)
}

/// `line` without ANSI escape sequences (CSI and OSC).
fn strip_ansi(line: &str) -> String {
    if !line.contains('\x1b') {
        return line.to_string();
    }
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('[') => {
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            Some(']') => {
                while let Some(c) = chars.next() {
                    if c == '\x07' || (c == '\x1b' && chars.peek() == Some(&'\\')) {
                        chars.next_if_eq(&'\\');
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cargo_test_output(binaries: usize, tests: usize) -> String {
        let mut out = String::new();
        for b in 0..binaries {
            out.push_str(&format!(
                "     Running unittests src/lib.rs (target/debug/deps/crate{b}-abc)\n\nrunning {tests} tests\n"
            ));
            for t in 0..tests {
                out.push_str(&format!("test module::tests::case_{b}_{t} ... ok\n"));
            }
            out.push_str(&format!(
                "\ntest result: ok. {tests} passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.02s\n\n"
            ));
        }
        out
    }

    #[test]
    fn a_passing_cargo_test_becomes_one_summary_line() {
        let out = cargo_test_output(6, 40);
        let c = condense("cargo test --workspace", &out, "").unwrap();
        assert!(c.stdout.len() < 300, "{}", c.stdout);
        assert!(
            c.stdout.contains("240 passed; 0 failed; 6 ignored"),
            "{}",
            c.stdout
        );
        assert!(c.stdout.contains("across 6 test binaries"));
    }

    #[test]
    fn a_failing_cargo_test_keeps_the_failure_and_its_output_whole() {
        let mut out = cargo_test_output(1, 60);
        out.push_str(
            "running 2 tests\ntest parser::tests::reads_header ... FAILED\ntest parser::tests::ok_one ... ok\n\n\
             failures:\n\n---- parser::tests::reads_header stdout ----\n\
             thread 'parser::tests::reads_header' panicked at src/parser.rs:42:9:\n\
             assertion `left == right` failed\n  left: 3\n right: 4\n\n\
             failures:\n    parser::tests::reads_header\n\n\
             test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out\n",
        );
        let c = condense("cargo test", &out, "").unwrap();
        for kept in [
            "test parser::tests::reads_header ... FAILED",
            "panicked at src/parser.rs:42:9",
            "  left: 3",
            " right: 4",
            "test result: FAILED. 1 passed; 1 failed",
        ] {
            assert!(c.stdout.contains(kept), "lost {kept:?}:\n{}", c.stdout);
        }
        assert!(!c.stdout.contains("... ok"));
    }

    #[test]
    fn a_programs_own_output_is_never_taken_for_cargo_progress() {
        let out = "Updating 3 rows\nAdding user bob\nInstalling hooks\n".repeat(200);
        let err = "   Compiling demo v0.1.0\n".repeat(100);
        let c = condense("cargo run --bin migrate", &out, &err).unwrap();
        assert!(c
            .stdout
            .starts_with("Updating 3 rows\nAdding user bob\nInstalling hooks\n"));
        assert_eq!(c.stdout.lines().count(), 600, "stdout is the program's");
        assert!(c.stderr.trim().is_empty());
    }

    #[test]
    fn repeats_are_folded_with_a_count() {
        let out = "0\n".repeat(40);
        let err = "   Compiling demo v0.1.0\n".repeat(200);
        let c = condense("cargo run", &out, &err).unwrap();
        assert_eq!(c.stdout, "0\n[the line above repeated 39 more times]\n");
    }

    #[test]
    fn a_chain_is_condensed_only_behind_a_cd() {
        assert_eq!(family_of("cd app && cargo build"), Some(Family::CargoBuild));
        assert_eq!(family_of("./gen.sh && cargo build"), None);
    }

    #[test]
    fn a_failing_run_still_ends_on_its_failure_summary() {
        let mut out = cargo_test_output(3, 30);
        out.push_str(
            "running 1 test\ntest broken ... FAILED\n\nfailures:\n    broken\n\n\
             test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out\n",
        );
        let c = condense("cargo test", &out, "").unwrap();
        let last = c.stdout.trim_end().lines().last().unwrap();
        assert!(last.starts_with("test result: FAILED."), "{}", c.stdout);
        assert!(c.stdout.contains("90 passed; 0 failed"));
    }

    #[test]
    fn build_progress_goes_and_diagnostics_stay() {
        let mut err = String::new();
        for i in 0..80 {
            err.push_str(&format!("   Compiling dep{i} v1.0.{i}\n"));
        }
        err.push_str(
            "warning: unused variable: `x`\n --> src/main.rs:3:9\n  |\n3 |     let x = 1;\n  |         ^\n\n\
             error[E0308]: mismatched types\n --> src/lib.rs:9:5\n\n    Finished `dev` profile in 3s\n",
        );
        let c = condense("cd crates && cargo build -p harness-cli", "", &err).unwrap();
        assert!(!c.stderr.contains("Compiling"));
        assert!(c.stderr.contains("warning: unused variable"));
        assert!(c.stderr.contains("3 |     let x = 1;"));
        assert!(c.stderr.contains("error[E0308]: mismatched types"));
        assert_eq!(c.dropped_lines, 80);
    }

    #[test]
    fn pytest_keeps_failures_and_the_summary() {
        let mut out = String::from("============ test session starts ============\n");
        for i in 0..60 {
            out.push_str(&format!(
                "tests/test_mod{i}.py ........................ [{:>3}%]\n",
                i
            ));
        }
        out.push_str("tests/test_api.py ..F.                     [100%]\n\n=================== FAILURES ===================\n\
             ___________ test_login ___________\n    assert resp.status == 200\nE   assert 401 == 200\n\
             ========= 1 failed, 1443 passed in 12.3s =========\n");
        let c = condense("uv run pytest -q", &out, "").unwrap();
        assert!(!c.stdout.contains("test_mod5.py"));
        assert!(
            c.stdout.contains("tests/test_api.py ..F."),
            "a file with a failure stays"
        );
        assert!(c.stdout.contains("E   assert 401 == 200"));
        assert!(c.stdout.contains("1 failed, 1443 passed"));
    }

    #[test]
    fn git_transfer_progress_goes() {
        let err = "Enumerating objects: 15, done.\nCounting objects: 100% (15/15), done.\n\
                   Delta compression using up to 12 threads\nCompressing objects: 100% (8/8), done.\n\
                   Writing objects: 100% (8/8), 2.10 KiB | 2.10 MiB/s, done.\n\
                   Total 8 (delta 6), reused 0 (delta 0), pack-reused 0\n\
                   remote: Resolving deltas: 100% (6/6), completed with 6 local objects.\n"
            .repeat(8)
            + "To github.com:org/repo.git\n   1b76319..de48958  main -> main\n";
        let c = condense("git push origin main", "", &err).unwrap();
        assert_eq!(
            c.stderr.trim(),
            "To github.com:org/repo.git\n   1b76319..de48958  main -> main"
        );
    }

    #[test]
    fn a_filter_cannot_clear_failed_checks_or_claim_a_timeout_passed() {
        assert_eq!(
            test_outcome("go test ./... | tail", "exit_code: 0\nok"),
            None
        );
        assert_eq!(test_outcome("pytest", "exit_code: timeout"), Some(false));
        assert_eq!(test_outcome("cargo test", "exit_code: still-running"), None);
        assert_eq!(test_outcome("go test ./...", "exit_code: 0"), Some(true));
        assert_eq!(test_outcome("grep foo bar", "exit_code: 1"), None);
    }

    #[test]
    fn piped_unknown_and_small_output_are_left_alone() {
        let out = cargo_test_output(4, 40);
        assert!(condense("cargo test 2>&1 | tail -40", &out, "").is_none());
        assert!(condense("ls -la", &out, "").is_none());
        assert!(condense("cargo test", "test a ... ok\n", "").is_none());
        // `||` is not a pipe.
        assert!(!has_pipe("cargo test || echo failed"));
        assert!(has_pipe("cargo test|grep FAIL"));
        assert!(condense("cd crates && cargo test", &out, "").is_some());
    }

    #[test]
    fn the_command_is_found_behind_env_runners_and_chains() {
        assert_eq!(
            family_of("RUST_LOG=debug cargo t -p x"),
            Some(Family::CargoTest)
        );
        assert_eq!(family_of("cd app && npx vitest run"), Some(Family::JsTest));
        assert_eq!(family_of("python3 -m pytest tests/"), Some(Family::Pytest));
        assert_eq!(family_of("poetry run pytest"), Some(Family::Pytest));
        assert_eq!(family_of("pnpm exec jest"), Some(Family::JsTest));
        assert_eq!(family_of("npm run test:unit"), Some(Family::JsTest));
        assert_eq!(family_of("cargo +nightly clippy"), Some(Family::CargoBuild));
        assert_eq!(family_of("/usr/bin/make -j8"), Some(Family::Make));
        assert_eq!(family_of("cargo test; echo done"), None);
        assert_eq!(family_of("git status"), None);
    }

    #[test]
    fn ansi_and_carriage_return_progress_are_cleaned() {
        assert_eq!(strip_ansi("\x1b[32mok\x1b[0m"), "ok");
        assert_eq!(strip_ansi("\x1b]8;;http://x\x07link\x1b]8;;\x07"), "link");
        let out = "Receiving objects:  10%\rReceiving objects: 100% (9/9), done.\n".repeat(60);
        let c = condense("git clone https://x/y.git", "", &out).unwrap();
        assert!(c.stderr.trim().is_empty(), "{:?}", c.stderr);
    }
}
