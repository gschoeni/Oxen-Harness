use serde_json::json;

use super::*;

fn stored(seq: i64, message: Value) -> StoredMessage {
    StoredMessage {
        seq,
        created_at: 0,
        synthetic: false,
        message,
    }
}

fn call(id: &str, name: &str, args: Value) -> Value {
    json!({"id": id, "type": "function",
           "function": {"name": name, "arguments": args.to_string()}})
}

fn conversation() -> Vec<StoredMessage> {
    vec![
        stored(0, json!({"role": "system", "content": "You are helpful."})),
        stored(1, json!({"role": "user", "content": "why is it slow"})),
        stored(
            2,
            json!({"role": "assistant", "content": "Let me look.",
                   "reasoning_content": "They mean the query.\nCheck the index.",
                   "tool_calls": [call("a", "run_shell", json!({"command": "cargo bench"}))]}),
        ),
        stored(
            3,
            json!({"role": "tool", "tool_call_id": "a", "content": "exit_code: 1\nboom at line nine"}),
        ),
        stored(
            4,
            json!({"role": "assistant", "content": "The index is missing."}),
        ),
        stored(5, json!({"role": "user", "content": "thanks"})),
        stored(6, json!({"role": "assistant", "content": "Any time."})),
    ]
}

fn fill(doc: &mut Doc, messages: Vec<StoredMessage>) {
    for message in messages {
        doc.append(message);
    }
}

fn doc(detail: Detail, height: usize) -> Doc {
    let mut doc = Doc::new(Ui::plain(), detail, PathBuf::new());
    doc.resize(60, height);
    fill(&mut doc, conversation());
    doc
}

fn text(doc: &mut Doc) -> Vec<String> {
    let (rows, _) = doc.window();
    let rows = rows
        .into_iter()
        .map(|r| plain(&r.text).trim_end().to_string());
    rows.filter(|r| !r.is_empty()).collect()
}

fn has(doc: &mut Doc, wanted: &str) -> bool {
    text(doc).iter().any(|r| r.contains(wanted))
}

fn long_conversation(turns: i64) -> Vec<StoredMessage> {
    let turn = |n: i64| {
        [
            stored(
                n * 2,
                json!({"role": "user", "content": format!("question {n}")}),
            ),
            stored(
                n * 2 + 1,
                json!({"role": "assistant", "content": format!("answer {n}")}),
            ),
        ]
    };
    (0..turns).flat_map(turn).collect()
}

#[test]
fn plan_mode_instructions_are_not_questions_or_answers() {
    let mut doc = doc(Detail::Steps, 120);
    let turn = doc.turn;
    for (seq, role, content) in [
        (7, "user", PLAN_MODE_ENTER),
        (8, "assistant", PLAN_MODE_ENTER_ACK),
        (9, "user", PLAN_MODE_EXIT),
        (10, "assistant", PLAN_MODE_EXIT_ACK),
    ] {
        doc.append(stored(seq, json!({"role": role, "content": content})));
    }
    assert_eq!(doc.turn, turn);
    assert_eq!(doc.last_seq, 10);
    assert!(!has(&mut doc, "<plan-mode>"));
    assert!(!has(&mut doc, "Understood"));
    doc.set_detail(Detail::Talk);
    assert!(has(&mut doc, "Any time."));
    doc.append(stored(
        11,
        json!({"role":"user","content":"<plan-mode>my example</plan-mode>"}),
    ));
    assert!(has(&mut doc, "my example"));
    doc.append(stored(
        12,
        json!({"role":"assistant","content":PLAN_MODE_EXIT_ACK}),
    ));
    assert!(has(&mut doc, "Understood"), "a real reply stays visible");
}

#[test]
fn plan_approval_shows_the_path_until_explicitly_opened() {
    let mut doc = doc(Detail::Steps, 80);
    let path = ".oxen-harness/plans/cache.md";
    let prompt = harness_agent::plan_approved_prompt(path, "Use a cache");
    let pending = doc.unsaved_prompt(&prompt).join("\n");
    assert!(pending.contains(path));
    assert!(!pending.contains("Use a cache"));
    doc.append(stored(7, json!({"role":"user","content":prompt})));
    assert!(has(&mut doc, path));
    assert!(!has(&mut doc, "<approved-plan"));
    assert!(!has(&mut doc, "Use a cache"));
    doc.step_to_edge(true);
    doc.toggle_raw();
    assert!(has(&mut doc, "Use a cache"));
}

#[test]
fn plan_steps_open_on_request() {
    let mut doc = doc(Detail::Steps, 80);
    let args = json!({"plan":[{"content":"Use a cache","status":"pending"}]});
    doc.append(stored(
        7,
        json!({"role":"assistant","tool_calls":[call("b", harness_tools::PLAN_TOOL, args)]}),
    ));
    assert!(has(&mut doc, "0/1"));
    assert!(!has(&mut doc, "Use a cache"));
    doc.set_detail(Detail::All);
    assert!(!has(&mut doc, "Use a cache"));
    doc.step_to_edge(true);
    doc.toggle();
    assert!(has(&mut doc, "Use a cache"));
}

#[test]
fn only_explicitly_opened_plans_show_their_diff_in_full_detail() {
    let mut doc = doc(Detail::All, 80);
    let regular = json!({"path":"plans/cache.md","contents":"Ordinary notes"});
    let plan = json!({"path":"./.oxen-harness/plans/cache.md","content":"Use a cache"});
    doc.append(stored(
        7,
        json!({"role":"assistant","tool_calls":[
            call("b", "write_file", regular), call("c", "write_file", plan)
        ]}),
    ));
    assert!(has(&mut doc, "Ordinary notes"));
    assert!(has(&mut doc, ".oxen-harness/plans/cache.md"));
    assert!(!has(&mut doc, "Use a cache"));
    doc.step_to_edge(true);
    doc.toggle();
    assert!(has(&mut doc, "Use a cache"));
}

#[test]
fn the_conversation_level_is_only_what_was_said() {
    let mut doc = doc(Detail::Talk, 40);
    assert_eq!(
        text(&mut doc),
        [
            "  ❯ why is it slow",
            "  ▸ The index is missing.",
            "  ❯ thanks",
            "    Any time.",
        ]
    );
}

#[test]
fn the_steps_level_gives_each_step_one_line() {
    let mut doc = doc(Detail::Steps, 40);
    let rows = text(&mut doc);
    assert!(
        rows.iter()
            .any(|r| r.contains("▸ thought  They mean the query.")),
        "{rows:?}"
    );
    assert!(
        rows.iter()
            .any(|r| r.contains("▸ shell  cargo bench  exit 1")),
        "{rows:?}"
    );
    assert!(
        !rows.iter().any(|r| r.contains("boom at line nine")),
        "{rows:?}"
    );
}

#[test]
fn everything_opens_thoughts_and_results() {
    let mut doc = doc(Detail::All, 60);
    assert!(has(&mut doc, "┊ Check the index."));
    assert!(has(&mut doc, "│ boom at line nine"));
}

#[test]
fn a_fold_lasts_until_the_level_changes() {
    let mut doc = doc(Detail::Steps, 40);
    doc.step_to_edge(false);
    while !doc.copy_text().is_some_and(|t| t.contains("cargo bench")) {
        doc.step(true);
    }
    doc.toggle();
    assert!(has(&mut doc, "boom at line nine"));
    doc.toggle();
    assert!(!has(&mut doc, "boom at line nine"));
    doc.toggle();
    doc.set_detail(Detail::Talk);
    doc.set_detail(Detail::Steps);
    assert!(!has(&mut doc, "boom at line nine"));
}

#[test]
fn what_was_said_never_folds() {
    let mut doc = doc(Detail::Steps, 40);
    doc.step_to_edge(true);
    doc.toggle();
    assert!(!has(&mut doc, "▸ said"), "{:?}", text(&mut doc));
    doc.step(false);
    doc.toggle();
    assert!(!has(&mut doc, "▸ you"), "{:?}", text(&mut doc));
    assert!(has(&mut doc, "Any time."));
}

#[test]
fn opening_an_answer_shows_the_steps_behind_it() {
    let mut doc = doc(Detail::Talk, 40);
    doc.step_to_edge(false);
    doc.step(true);
    doc.toggle();
    assert!(has(&mut doc, "cargo bench"));
    doc.toggle();
    assert!(!has(&mut doc, "cargo bench"));
}

#[test]
fn raw_shows_the_stored_message() {
    let mut doc = doc(Detail::Steps, 40);
    doc.step_to_edge(true);
    doc.toggle_raw();
    assert!(has(&mut doc, "\"role\": \"assistant\""));
    doc.toggle_raw();
    assert!(has(&mut doc, "Any time."));
}

#[test]
fn new_messages_move_the_window_only_when_it_is_at_the_end() {
    let mut doc = Doc::new(Ui::plain(), Detail::Steps, PathBuf::new());
    doc.resize(60, 6);
    fill(&mut doc, long_conversation(20));
    assert!(has(&mut doc, "answer 19"));
    doc.append(stored(40, json!({"role": "user", "content": "one more"})));
    assert!(has(&mut doc, "one more"));

    doc.scroll_page(false);
    let before = text(&mut doc);
    doc.append(stored(41, json!({"role": "assistant", "content": "sure"})));
    doc.set_live(vec!["typing".into(); 5]);
    assert_eq!(text(&mut doc), before);
    doc.scroll_to_end();
    assert!(has(&mut doc, "typing"));
}

#[test]
fn a_reply_taller_than_the_window_can_be_scrolled_while_it_is_written() {
    let mut doc = Doc::new(Ui::plain(), Detail::All, PathBuf::new());
    doc.resize(60, 6);
    fill(&mut doc, long_conversation(3));
    let thought = |rows: usize| {
        (0..rows)
            .map(|n| format!("thinking {n}"))
            .collect::<Vec<_>>()
    };
    doc.set_live(thought(20));
    doc.scroll_by(-3);
    assert!(!doc.following());
    let read = text(&mut doc);
    doc.set_live(thought(40));
    assert_eq!(text(&mut doc), read);

    let stored_thought =
        json!({"role": "assistant", "content": "", "reasoning_content": thought(40).join("\n")});
    doc.append(stored(6, stored_thought));
    doc.set_live(Vec::new());
    assert!(!doc.following());
    assert!(has(&mut doc, "thinking 12"), "{:?}", text(&mut doc));
}

#[test]
fn the_reading_position_survives_a_resize_and_folds_above_it() {
    let mut doc = Doc::new(Ui::plain(), Detail::Steps, PathBuf::new());
    doc.resize(60, 6);
    let mut messages = conversation();
    messages.extend(long_conversation(30).into_iter().map(|mut m| {
        m.seq += 10;
        m
    }));
    fill(&mut doc, messages);
    doc.scroll_by(-30);
    // The first line can be the question above, which is drawn to fit.
    let top = text(&mut doc)[1].clone();
    doc.resize(40, 6);
    assert_eq!(text(&mut doc)[1], top);
    doc.set_detail(Detail::All);
    assert_eq!(text(&mut doc)[1], top);
}

#[test]
fn stepping_back_a_turn_lands_on_what_was_asked() {
    let mut doc = Doc::new(Ui::plain(), Detail::Steps, PathBuf::new());
    doc.resize(60, 6);
    fill(&mut doc, long_conversation(20));
    doc.start_browsing(true);
    doc.step_turn(false);
    doc.step_turn(false);
    doc.step_turn(false);
    assert!(
        text(&mut doc)[0].contains("question 17"),
        "{:?}",
        text(&mut doc)
    );
    doc.step_turn(true);
    assert!(text(&mut doc)[0].contains("question 18"));
}

#[test]
fn search_opens_what_the_match_is_folded_inside() {
    let mut doc = doc(Detail::Talk, 40);
    doc.set_query("Line Nine");
    doc.step_match(true);
    assert_eq!(doc.matches(), (1, 1));
    assert!(has(&mut doc, "boom at line nine"));
}

#[test]
fn agents_sit_between_their_call_and_the_next_one() {
    let mut doc = Doc::new(Ui::plain(), Detail::Steps, PathBuf::new());
    doc.resize(80, 20);
    let agents = json!({"agents": [{"name": "left", "prompt": "go left"},
                                   {"name": "right", "prompt": "go right"}]});
    let message = json!({"role": "assistant", "tool_calls": [
        call("a", "spawn_agents", agents),
        call("b", "read_file", json!({"path": "after.rs"})),
    ]});
    fill(&mut doc, vec![stored(0, message)]);
    let tasks = doc.agent_tasks();
    assert_eq!(tasks.len(), 2);
    let links = tasks.iter().map(|(_, name, _)| AgentLink {
        session: format!("{name}-session"),
        name: name.clone(),
        messages: 3,
        state: "done",
    });
    let links: Vec<AgentLink> = links.collect();
    doc.link_agents(tasks[0].0, links.clone());
    doc.link_agents(tasks[0].0, links);
    let rows = text(&mut doc);
    assert_eq!(rows.len(), 4, "{rows:?}");
    assert!(rows[1].contains("left  3 messages · done"), "{rows:?}");
    assert!(rows[3].contains("after.rs"), "{rows:?}");
    doc.step_to_edge(false);
    doc.step(true);
    assert_eq!(doc.agent_at_cursor().unwrap().session, "left-session");
}

#[test]
fn a_notice_stays_where_it_was_said() {
    let mut doc = doc(Detail::Talk, 40);
    doc.note(vec!["  model set".into()]);
    doc.append(stored(7, json!({"role": "user", "content": "go on"})));
    let rows = text(&mut doc);
    let at = |wanted: &str| rows.iter().position(|r| r.contains(wanted)).unwrap();
    assert!(at("Any time.") < at("model set"), "{rows:?}");
    assert!(at("model set") < at("go on"), "{rows:?}");
}

#[test]
fn control_characters_in_output_never_reach_the_screen() {
    let mut doc = Doc::new(Ui::plain(), Detail::All, PathBuf::new());
    doc.resize(60, 30);
    let edit =
        json!({"path": "a.go", "old_string": "\tx := 1\u{1b}[2J", "new_string": "\tx := 2\r"});
    fill(
        &mut doc,
        vec![
            stored(
                0,
                json!({"role": "assistant", "content": "```go\n\treturn\u{1b}[2J\n```",
                   "tool_calls": [call("a", "run_shell", json!({"command": "x"})),
                                  call("b", "edit_file", edit)]}),
            ),
            stored(
                1,
                json!({"role": "tool", "tool_call_id": "a", "content": "\u{1b}[2Jred\u{7}\r\n\tindented"}),
            ),
        ],
    );
    let mut reply = crate::screen::Writing::default();
    for piece in ["```go\n", "\tret", "urn\u{1b}[2J\n", "\tunfinished\r"] {
        reply.say(&Ui::plain(), piece);
    }
    doc.set_live(reply.rows(&Ui::plain(), 60, 0));
    for wanted in ["        return", "    x := 2", "        unfinished"] {
        assert!(has(&mut doc, wanted), "{:?}", text(&mut doc));
    }
    let (rows, _) = doc.window();
    for row in rows {
        assert!(!row.text.contains(char::is_control), "{:?}", row.text);
    }
}

#[test]
fn indentation_in_code_and_output_is_kept() {
    let mut doc = Doc::new(Ui::plain(), Detail::All, PathBuf::new());
    doc.resize(40, 20);
    let run = call("a", "run_shell", json!({"command": "x"}));
    let output = "def f():\n    return  1";
    fill(
        &mut doc,
        vec![
            stored(0, json!({"role": "assistant", "tool_calls": [run]})),
            stored(
                1,
                json!({"role": "tool", "tool_call_id": "a", "content": output}),
            ),
        ],
    );
    assert!(has(&mut doc, "│     return  1"));
}

#[test]
fn a_commands_output_folds_at_the_conversation_level_and_a_warning_does_not() {
    let mut doc = doc(Detail::Steps, 60);
    doc.note(vec![
        "  ❯ /usage".into(),
        "a".into(),
        "b".into(),
        "last row".into(),
    ]);
    doc.note(vec!["  ⚠ the connection dropped".into()]);
    assert!(has(&mut doc, "last row"));
    doc.set_detail(Detail::Talk);
    assert!(has(&mut doc, "▸ output  ❯ /usage  4 lines"));
    assert!(!has(&mut doc, "last row"));
    assert!(has(&mut doc, "the connection dropped"));
}

#[test]
fn a_log_line_is_a_step_and_never_part_of_the_conversation() {
    let mut doc = doc(Detail::Steps, 60);
    doc.log("\u{1b}[33m WARN\u{1b}[0m checkpoint: gave up");
    assert!(
        has(&mut doc, "▸ log   WARN checkpoint: gave up"),
        "{:?}",
        text(&mut doc)
    );
    doc.set_detail(Detail::Talk);
    assert!(!has(&mut doc, "gave up"));
}

#[test]
fn the_banner_leaves_the_conversation_level_once_there_is_one() {
    let mut doc = Doc::new(Ui::plain(), Detail::Talk, PathBuf::new());
    doc.resize(60, 20);
    doc.note(vec!["BANNER".into(); 10]);
    assert!(has(&mut doc, "BANNER"));
    fill(&mut doc, conversation());
    assert!(!has(&mut doc, "BANNER"));
    doc.set_detail(Detail::Steps);
    doc.resize(60, 40);
    assert!(has(&mut doc, "BANNER"));
}

#[test]
fn an_image_says_where_it_is() {
    let image = |url: &str| json!({"type": "image_url", "image_url": {"url": url}});
    let path = ".oxen-harness/attachments/ox.png";
    let content = json!([{"type": "text", "text": "look"}, image(path),
                         image("data:image/png;base64,AAAA")]);
    let mut doc = Doc::new(Ui::plain(), Detail::Steps, PathBuf::new());
    doc.resize(60, 20);
    doc.append(stored(0, json!({"role": "user", "content": content})));
    let wanted = ["  ❯ look", &format!("    [image: {path}]"), "    [image]"];
    assert_eq!(text(&mut doc), wanted);
}

#[test]
fn a_thought_shows_the_way_our_own_messages_store_it() {
    for message in [
        json!({"role": "assistant", "content": "ok",
               "kept_reasoning": {"author": "m", "field": "reasoning", "text": "hm, oxen"}}),
        json!({"role": "assistant", "content": "ok", "reasoning": "hm, oxen"}),
    ] {
        let mut doc = Doc::new(Ui::plain(), Detail::Steps, PathBuf::new());
        doc.resize(60, 20);
        doc.append(stored(0, message));
        assert!(has(&mut doc, "hm, oxen"));
    }
}

fn calling(name: &str, args: &str) -> Doc {
    let mut doc = Doc::new(Ui::plain(), Detail::All, PathBuf::new());
    doc.resize(60, 30);
    let call = json!({"id": "c", "type": "function",
                      "function": {"name": name, "arguments": args}});
    doc.append(stored(
        0,
        json!({"role": "assistant", "tool_calls": [call]}),
    ));
    doc
}

#[test]
fn a_call_says_whether_it_waits_runs_or_was_cut_off() {
    let mut old = calling("run_shell", r#"{"command":"ls"}"#);
    assert!(has(&mut old, "interrupted"));
    let mut doc = Doc::new(Ui::plain(), Detail::All, PathBuf::new());
    doc.resize(60, 30);
    doc.set_activity(Activity::Told);
    let call = json!({"id": "c", "type": "function",
                      "function": {"name": "run_shell", "arguments": r#"{"command":"ls"}"#}});
    doc.append(stored(
        0,
        json!({"role": "assistant", "tool_calls": [call]}),
    ));
    assert!(has(&mut doc, "waiting"));
    doc.start_call("c", r#"{"command":"ls -la"}"#);
    assert!(has(&mut doc, "running"));
    assert!(has(&mut doc, "ls -la"), "it shows what really ran");
    doc.start_call("c", r#"{"command":"ls -la … [arguments omitted"#);
    assert!(has(&mut doc, "ls"), "cut arguments show what was asked");
    doc.set_result("c", "exit_code: 0\nfiles");
    assert!(has(&mut doc, "2 lines"));
}

#[test]
fn a_result_that_came_after_its_call_was_printed_is_printed_too() {
    let mut doc = calling("run_shell", r#"{"command":"ls"}"#);
    doc.set_activity(Activity::Told);
    assert!(!doc.unprinted_rows().is_empty());
    assert!(doc.unprinted_rows().is_empty());
    doc.set_result("c", "exit_code: 0\nfound it");
    assert!(doc.unprinted_rows().join("\n").contains("found it"));
    assert!(doc.unprinted_rows().is_empty());
}

#[test]
fn a_tool_name_or_exit_code_cannot_move_the_cursor() {
    let mut doc = calling("evil\u{1b}[2J\rtool", "{}");
    doc.set_result("c", "exit_code: 1\u{1b}[5A\u{7}");
    let (rows, _) = doc.window();
    let header = &rows[0].text;
    assert!(header.contains("tool") && header.contains("exit 1"));
    assert!(!header.contains(char::is_control), "{header:?}");
}

#[test]
fn long_code_keeps_every_space_when_it_wraps() {
    let line = format!("    let s = \"a   b\";{}  // end", "  x".repeat(20));
    let rows = markdown_rows(&Ui::plain(), &format!("```\n{line}\n```"), 40);
    let joined: String = rows.iter().map(|r| plain(r)).collect();
    assert!(joined.contains(&line), "{rows:?}");
}

#[test]
fn a_later_turn_does_not_bring_back_a_call_that_was_cut_off() {
    let mut doc = calling("run_shell", r#"{"command":"ls"}"#);
    doc.set_activity(Activity::Told);
    doc.start_call("c", "{}");
    doc.set_activity(Activity::Idle);
    doc.set_activity(Activity::Told);
    assert!(has(&mut doc, "interrupted"));
}

#[test]
fn a_whole_result_is_printed_after_its_preview_was() {
    let mut doc = calling("run_shell", r#"{"command":"ls"}"#);
    doc.set_result("c", "the start");
    doc.unprinted_rows();
    doc.set_result("c", "the start");
    assert!(doc.unprinted_rows().is_empty(), "nothing new in it");
    doc.set_result("c", "the start\nand the rest");
    assert!(doc.unprinted_rows().join("\n").contains("and the rest"));
}

#[test]
fn a_note_printed_before_stays_that_way_in_another_session() {
    let mut doc = Doc::new(Ui::plain(), Detail::Steps, PathBuf::new());
    doc.note_again(vec!["restored 4 messages".into()]);
    let mut other = Doc::new(Ui::plain(), Detail::Steps, PathBuf::new());
    other.keep_notes_of(&doc);
    assert!(has(&mut other, "restored 4"));
    assert!(other.unprinted_rows().is_empty());
}

#[test]
fn wrapped_links_keep_the_full_target_on_every_row() {
    let url = "https://example.org/path/0123456789?q=hello&lang=en";
    for text in [url.to_string(), format!("[read this guide]({url})")] {
        let rows = markdown_rows(&Ui::plain(), &text, 18);
        assert!(rows.len() > 1);
        for row in rows {
            assert_eq!(web_link(&row, 0).as_deref(), Some(url), "{row:?}");
        }
    }
}

#[test]
fn non_web_links_and_trailing_punctuation_do_not_open() {
    for url in [
        "file:///tmp/test",
        "javascript:alert(1)",
        "data:text/plain,x",
        "--help",
    ] {
        assert_eq!(web_link(&crate::graphics::hyperlink("label", url), 1), None);
    }
    let line = "(https://example.org/).";
    assert_eq!(web_link(line, 0), None);
    assert_eq!(web_link(line, 21), None);
}
