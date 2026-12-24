//! `/tasks` — the session's background shell commands: what is running, for
//! how long, what it last printed; `/tasks watch <n|id>` follows one's output
//! live until Ctrl-C detaches (the task keeps running); `/tasks kill <n|id>`
//! stops one.

use harness_tools::tasks::TaskSummary;

use crate::theme::Ui;

fn status_word(task: &TaskSummary) -> String {
    if task.running {
        "running".into()
    } else if task.killed {
        "killed".into()
    } else {
        match task.exit_code {
            Some(0) => "done".into(),
            Some(code) => format!("exit {code}"),
            None => "ended".into(),
        }
    }
}

pub(crate) async fn handle_repl(rest: Option<String>, ui: &Ui) {
    let Some(registry) = crate::endpoint::background_tasks() else {
        println!(
            "  {}",
            ui.dim("Background tasks are not available in this session.")
        );
        return;
    };
    let tasks = registry.snapshot().await;
    let mut words = rest.as_deref().unwrap_or("").split_whitespace();
    match (words.next(), words.next()) {
        (Some("watch"), Some(which)) => {
            let Some(task) = find(&tasks, which) else {
                println!("  {}", ui.red(&format!("no background task {which}")));
                return;
            };
            watch(&registry, task, ui).await;
        }
        (Some("kill"), Some(which)) => {
            let task = find(&tasks, which);
            let Some(task) = task else {
                println!("  {}", ui.red(&format!("no background task {which}")));
                return;
            };
            match registry.kill(task.id).await {
                Ok(note) => println!("  {}", ui.dim(&note)),
                Err(e) => println!("  {}", ui.red(&e.to_string())),
            }
        }
        _ => {
            if tasks.is_empty() {
                println!(
                    "  {}",
                    ui.dim("No background tasks — run_shell with is_background, or a long command, starts one.")
                );
                return;
            }
            println!("  {}", ui.brown("BACKGROUND TASKS"));
            for (index, task) in tasks.iter().enumerate() {
                let status = status_word(task);
                let status = if task.running {
                    ui.title(&status)
                } else if status == "done" {
                    ui.green(&status)
                } else {
                    ui.red(&status)
                };
                println!(
                    "  {:>2}. {} {} {}",
                    index + 1,
                    ui.cream(&crate::render::truncate(&task.command, 48)),
                    status,
                    ui.dim(&format!(
                        "{}s{}",
                        task.elapsed_secs,
                        if task.last_line.is_empty() {
                            String::new()
                        } else {
                            format!(" · {}", crate::render::truncate(&task.last_line, 60))
                        }
                    )),
                );
            }
            println!(
                "  {}",
                ui.dim("/tasks watch <n> follows one · /tasks kill <n> stops one · finished output wakes the agent on its own")
            );
        }
    }
}

/// A task named by its position in the list (`2`) or by its id.
fn find<'a>(tasks: &'a [TaskSummary], which: &str) -> Option<&'a TaskSummary> {
    which
        .parse::<usize>()
        .ok()
        .and_then(|n| tasks.get(n.checked_sub(1)?))
        .or_else(|| {
            which
                .parse::<u64>()
                .ok()
                .and_then(|id| tasks.iter().find(|t| t.id == id))
        })
}

/// How often a followed task's log is read for new output.
const WATCH_POLL: std::time::Duration = std::time::Duration::from_millis(400);

/// Follow a task's output as it is written, from its recent tail, until it
/// ends or Ctrl-C detaches. Detaching only stops the following: the task
/// keeps running, and its result still reaches the agent.
async fn watch(registry: &harness_tools::tasks::BackgroundTasks, task: &TaskSummary, ui: &Ui) {
    let _interrupts = crate::screen::TakesInterrupts::new();
    println!(
        "  {} {}",
        ui.brown(&format!("👁 following task {}:", task.id)),
        ui.cream(&crate::render::truncate(&task.command, 72)),
    );
    println!(
        "  {}",
        ui.dim("Ctrl-C stops following; the task keeps running")
    );
    let mut offset = 0;
    loop {
        let (text, next) = registry.read_log(task.id, offset).await;
        offset = next;
        if !text.is_empty() {
            print!("{text}");
            if !text.ends_with('\n') {
                println!();
            }
        }
        let still_running = registry
            .snapshot()
            .await
            .iter()
            .find(|t| t.id == task.id)
            .is_some_and(|t| t.running);
        if !still_running {
            // One last read: output written between the read and the exit.
            let (text, _) = registry.read_log(task.id, offset).await;
            print!("{text}");
            println!("  {}", ui.dim(&format!("task {} has ended", task.id)));
            return;
        }
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                println!("\n  {}", ui.dim(&format!("stopped following task {}; it is still running", task.id)));
                return;
            }
            () = tokio::time::sleep(WATCH_POLL) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn ctrl_c_belongs_to_a_watch_until_it_ends() {
        let dir = tempfile::tempdir().unwrap();
        let tasks = harness_tools::tasks::BackgroundTasks::new(dir.path().join("tasks"));
        let id = tasks
            .spawn("sleep 30", dir.path(), 1_000, &Default::default())
            .await
            .unwrap();
        let task = tasks.snapshot().await.remove(0);
        let ui = Ui::plain();
        assert!(!crate::screen::interrupts_taken());
        tokio::select! {
            biased;
            () = watch(&tasks, &task, &ui) => panic!("the task is still running"),
            () = async { assert!(crate::screen::interrupts_taken()) } => {}
        }
        assert!(!crate::screen::interrupts_taken());
        tasks.kill(id).await.unwrap();
    }
}
