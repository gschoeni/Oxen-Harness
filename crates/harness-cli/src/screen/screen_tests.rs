use harness_store::SessionMeta;
use serde_json::{json, Value};

use super::*;

fn store() -> (Arc<HistoryStore>, String) {
    let store = Arc::new(HistoryStore::open_in_memory().unwrap());
    let session = store.create_session(&SessionMeta::default()).unwrap();
    (store, session)
}

fn say(store: &HistoryStore, session: &str, role: &str, text: &str) {
    let message = json!({"role": role, "content": text});
    store.append_message(session, &message).unwrap();
}

fn screen(store: &Arc<HistoryStore>, session: &str) -> Screen {
    Screen::new(Ui::plain(), store.clone(), session, "")
}

fn rows(screen: &mut Screen) -> Vec<String> {
    let rows = screen.frame(60, 12, Vec::new());
    let rows = rows.iter().map(|r| doc::plain(r).trim_end().to_string());
    rows.filter(|r| !r.is_empty()).collect()
}

fn shows(screen: &mut Screen, text: &str) -> bool {
    rows(screen).iter().any(|r| r.contains(text))
}

fn press(screen: &mut Screen, code: KeyCode) -> Outcome {
    screen.key(KeyEvent::new(code, KeyModifiers::NONE), false)
}

fn at(kind: MouseEventKind, row: u16, column: u16) -> MouseEvent {
    MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

#[test]
fn a_reply_moves_from_the_stream_to_the_store_without_showing_twice() {
    let (store, session) = store();
    let mut screen = screen(&store, &session);
    let ui = Ui::plain();
    screen.writing.asked = Some("hello there".into());
    screen.writing.say(&ui, "Good **mor");
    assert!(shows(&mut screen, "hello there"));
    assert!(shows(&mut screen, "Good"));

    say(&store, &session, "user", "hello there");
    say(&store, &session, "assistant", "Good **morning**.");
    screen.sync();
    let said = rows(&mut screen)
        .iter()
        .filter(|r| r.contains("Good"))
        .count();
    let asked = rows(&mut screen)
        .iter()
        .filter(|r| r.contains("hello"))
        .count();
    assert_eq!((asked, said), (1, 1), "{:?}", rows(&mut screen));
}

#[test]
fn text_shows_before_its_line_is_finished() {
    let (store, session) = store();
    let mut screen = screen(&store, &session);
    let ui = Ui::plain();
    for piece in ["One line.\n\nAnother that is ", "still being wri"] {
        screen.writing.say(&ui, piece);
    }
    assert!(shows(&mut screen, "One line."));
    assert!(shows(&mut screen, "Another that is still being wri"));
}

#[test]
fn following_a_fork_shows_its_messages() {
    let (store, session) = store();
    say(&store, &session, "user", "first");
    say(&store, &session, "assistant", "second");
    let mut screen = screen(&store, &session);
    assert!(shows(&mut screen, "second"));
    let cut = store.fork_session(&session, Some(0)).unwrap();
    say(&store, &cut, "assistant", "another way");
    screen.follow_session(&cut);
    assert!(shows(&mut screen, "first"));
    assert!(shows(&mut screen, "another way"));
    assert!(!shows(&mut screen, "second"));
}

#[test]
fn tab_walks_the_conversation_and_escape_returns_to_writing() {
    let (store, session) = store();
    say(&store, &session, "user", "first");
    say(&store, &session, "assistant", "second");
    let mut screen = screen(&store, &session);
    rows(&mut screen);
    assert_eq!(press(&mut screen, KeyCode::Char('y')), Outcome::Ignored);
    assert!(screen.bar(80).is_none());
    press(&mut screen, KeyCode::Tab);
    assert!(screen.bar(80).is_some());
    let copied = press(&mut screen, KeyCode::Char('y'));
    assert_eq!(copied, Outcome::Copied("second".into()));
    press(&mut screen, KeyCode::Up);
    let copied = press(&mut screen, KeyCode::Char('y'));
    assert_eq!(copied, Outcome::Copied("first".into()));
    press(&mut screen, KeyCode::Esc);
    assert!(screen.bar(80).is_none());
}

#[test]
fn a_draft_keeps_the_tab_and_letter_keys() {
    let (store, session) = store();
    let mut screen = screen(&store, &session);
    let tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE);
    assert_eq!(screen.key(tab, true), Outcome::Ignored);
    let page = KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE);
    assert_eq!(screen.key(page, true), Outcome::Handled);
}

#[test]
fn an_agent_opens_as_a_conversation_of_its_own() {
    let (store, session) = store();
    let agents = json!({"agents": [{"name": "scout", "prompt": "look around"}]}).to_string();
    let call = json!({"id": "a", "type": "function",
                      "function": {"name": "spawn_agents", "arguments": agents}});
    let message: Value = json!({"role": "assistant", "tool_calls": [call]});
    store.append_message(&session, &message).unwrap();
    let meta = SessionMeta {
        parent_session: session.clone(),
        ..SessionMeta::default()
    };
    let agent = store.create_session(&meta).unwrap();
    say(&store, &agent, "user", "look around, then report");
    let mut screen = Screen::new(Ui::plain(), store.clone(), &session, "");
    screen.set_turn(true);
    screen.view().checked = Instant::now() - AGENT_NEWS;
    screen.sync();
    assert!(shows(&mut screen, "scout  1 messages · working"));
    assert!(screen.needs_ticks());

    press(&mut screen, KeyCode::Tab);
    press(&mut screen, KeyCode::Enter);
    assert!(shows(&mut screen, "look around, then report"));
    say(&store, &agent, "assistant", "nothing here");
    screen.sync();
    assert!(shows(&mut screen, "nothing here"));
    press(&mut screen, KeyCode::Esc);
    screen.view().checked = Instant::now() - AGENT_NEWS;
    screen.sync();
    assert!(shows(&mut screen, "scout  2 messages · done"));
}

#[test]
fn finding_narrows_with_each_letter() {
    let (store, session) = store();
    for text in ["the cat sat", "the car ran", "a dog"] {
        say(&store, &session, "user", text);
    }
    let mut screen = screen(&store, &session);
    press(&mut screen, KeyCode::Tab);
    for key in "/ca".chars() {
        press(&mut screen, KeyCode::Char(key));
    }
    assert!(doc::plain(&screen.bar(80).unwrap()[0]).contains("2 of 2"));
    press(&mut screen, KeyCode::Char('t'));
    assert!(doc::plain(&screen.bar(80).unwrap()[0]).contains("1 of 1"));
    press(&mut screen, KeyCode::Enter);
    assert_eq!(
        press(&mut screen, KeyCode::Char('y')),
        Outcome::Copied("the cat sat".into())
    );
}

#[test]
fn dragging_highlights_and_ctrl_c_copies_exactly_what_it_covers() {
    let (store, session) = store();
    say(&store, &session, "user", "hello world");
    let mut screen = screen(&store, &session);
    let drawn = screen.frame(60, 12, Vec::new());
    let row = drawn.iter().position(|r| r.contains("hello")).unwrap() as u16;
    let left = doc::plain(&drawn[row as usize]).find("world").unwrap();
    // The prompt mark before it is three bytes wide and one column across.
    let left = left as u16 - 2;
    let button = MouseButton::Left;
    screen.mouse(at(MouseEventKind::Down(button), row, left));
    screen.mouse(at(MouseEventKind::Drag(button), row, left + 4));
    let released = screen.mouse(at(MouseEventKind::Up(button), row, left + 4));
    assert_eq!(released, Outcome::Copied("world".into()));
    let drawn = screen.frame(60, 12, Vec::new());
    assert!(
        drawn.iter().any(|r| r.contains("\x1b[7mworld")),
        "{drawn:?}"
    );

    let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert_eq!(screen.key(ctrl_c, false), Outcome::Copied("world".into()));
    assert_eq!(screen.key(ctrl_c, false), Outcome::Ignored);
}

#[test]
fn clicking_a_step_opens_it() {
    let (store, session) = store();
    let message = json!({"role": "assistant", "content": "ok",
                         "reasoning_content": "first line\nsecond line"});
    store.append_message(&session, &message).unwrap();
    let mut screen = screen(&store, &session);
    let drawn = screen.frame(60, 12, Vec::new());
    let row = drawn.iter().position(|r| r.contains("thought")).unwrap() as u16;
    for kind in [MouseEventKind::Down, MouseEventKind::Up] {
        screen.mouse(at(kind(MouseButton::Left), row, 6));
    }
    assert!(shows(&mut screen, "second line"));
    assert!(
        screen.bar(80).is_none(),
        "a click leaves the keyboard alone"
    );
}

/// Three questions, each with an answer longer than the window.
fn long_chat() -> (Arc<HistoryStore>, String, Screen) {
    let (store, session) = store();
    for n in 1..=3 {
        say(&store, &session, "user", &format!("question {n}"));
        let answer: Vec<String> = (1..=20).map(|l| format!("- answer {n} line {l}")).collect();
        say(&store, &session, "assistant", &answer.join("\n"));
    }
    let screen = screen(&store, &session);
    (store, session, screen)
}

fn top(screen: &mut Screen) -> String {
    let rows = screen.frame(60, 12, Vec::new());
    doc::plain(&rows[0]).trim().to_string()
}

fn press_ctrl(screen: &mut Screen, key: char) {
    let key = KeyEvent::new(KeyCode::Char(key), KeyModifiers::CONTROL);
    assert_eq!(screen.key(key, true), Outcome::Handled);
}

fn click(screen: &mut Screen, row: u16, column: u16) {
    screen.mouse(at(MouseEventKind::Down(MouseButton::Left), row, column));
    screen.mouse(at(MouseEventKind::Up(MouseButton::Left), row, column));
}

#[test]
fn the_question_being_answered_stays_on_the_top_line() {
    let (_, _, mut screen) = long_chat();
    assert!(top(&mut screen).starts_with("❯ question 3"));
    assert!(top(&mut screen).ends_with("3 of 3"));
    click(&mut screen, 0, 5);
    let rows = rows(&mut screen);
    assert!(rows.iter().any(|r| r.contains("answer 3 line 1")));
    let asked = rows.iter().filter(|r| r.contains("question"));
    assert_eq!(asked.count(), 1, "{rows:?}");
}

#[test]
fn questions_are_a_key_apart_while_a_draft_is_open() {
    let (_, _, mut screen) = long_chat();
    top(&mut screen);
    for asked in ["question 3", "question 2", "question 1", "question 1"] {
        press_ctrl(&mut screen, 'p');
        let rows = rows(&mut screen);
        let shown = rows.iter().find(|r| r.contains("answer")).unwrap();
        let n = asked.trim_start_matches("question ");
        assert!(shown.contains(&format!("answer {n} line 1")), "{rows:?}");
    }
    press_ctrl(&mut screen, 'n');
    assert!(shows(&mut screen, "answer 2 line 1"));
    press_ctrl(&mut screen, 'n');
    press_ctrl(&mut screen, 'n');
    assert!(shows(&mut screen, "answer 3 line 20"));
    assert_eq!(screen.focus, Focus::Composer);
}

#[test]
fn what_arrives_below_a_reader_is_counted_and_a_click_away() {
    let (store, session, mut screen) = long_chat();
    top(&mut screen);
    press(&mut screen, KeyCode::PageUp);
    top(&mut screen);
    assert!(doc::plain(&screen.rule(60, 12)).contains("more"));
    say(&store, &session, "user", "question 4");
    screen.sync();
    assert!(doc::plain(&screen.rule(60, 12)).contains("↓ 1 new message "));
    say(&store, &session, "assistant", "answer 4");
    screen.sync();
    assert!(!shows(&mut screen, "answer 4"));
    let rule = doc::plain(&screen.rule(60, 12));
    assert!(rule.contains("↓ 2 new messages"), "{rule}");
    assert_eq!(crate::width::str_width(&rule), 60);
    click(&mut screen, 12, 30);
    assert!(shows(&mut screen, "answer 4"));
    assert!(!doc::plain(&screen.rule(60, 12)).contains("new"));
}

#[test]
fn help_opens_every_way_it_says_and_closes_to_where_you_were() {
    let (_, _, mut screen) = long_chat();
    top(&mut screen);
    let opens: [&dyn Fn(&mut Screen); 4] = [
        &|s| assert_eq!(press(s, KeyCode::Char('?')), Outcome::Handled),
        &|s| assert_eq!(press(s, KeyCode::F(1)), Outcome::Handled),
        &|s| {
            s.rule(60, 12);
            click(s, 12, 55);
        },
        &|s| s.show_help(),
    ];
    for open in opens {
        open(&mut screen);
        assert!(shows(&mut screen, "Getting around"));
        press(&mut screen, KeyCode::Esc);
        assert!(shows(&mut screen, "answer 3 line 20"));
        assert_eq!(screen.focus, Focus::Composer);
    }
    // With a draft open, a question mark is something being typed.
    let mark = KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE);
    assert_eq!(screen.key(mark, true), Outcome::Ignored);
}

#[test]
fn help_lists_every_command() {
    let page = help::lines(&Ui::plain(), "s").join("\n");
    for command in crate::repl::SLASH_COMMANDS {
        assert!(page.contains(command.name), "{}", command.name);
    }
}

#[test]
fn finding_from_a_draft_goes_back_to_it() {
    let (_, _, mut screen) = long_chat();
    top(&mut screen);
    press_ctrl(&mut screen, 'f');
    for c in "answer 1 line 7".chars() {
        press(&mut screen, KeyCode::Char(c));
    }
    assert!(shows(&mut screen, "answer 1 line 7"));
    press(&mut screen, KeyCode::Esc);
    assert_eq!(screen.focus, Focus::Composer);
    assert!(shows(&mut screen, "answer 1 line 7"), "the place is kept");
}

fn cell(screen: &mut Screen, text: &str) -> (u16, u16) {
    let drawn = screen.frame(60, 12, Vec::new());
    let row = drawn.iter().position(|r| r.contains(text)).unwrap();
    let line = doc::plain(&drawn[row]);
    let before = &line[..line.find(text).unwrap()];
    (row as u16, crate::width::str_width(before) as u16)
}

fn highlight_text(screen: &mut Screen, text: &str) {
    let (row, column) = cell(screen, text);
    let end = column + text.len() as u16 - 1;
    let left = MouseButton::Left;
    screen.mouse(at(MouseEventKind::Down(left), row, column));
    screen.mouse(at(MouseEventKind::Drag(left), row, end));
    screen.mouse(at(MouseEventKind::Up(left), row, end));
}

#[test]
fn a_highlight_keeps_its_text_while_a_reply_grows_and_is_stored() {
    let (store, session, mut screen) = long_chat();
    let ui = Ui::plain();
    let thought = "one\n\ntwo\n\nthree";
    let reply = "alpha one\n\nbravo two\n\n";
    let more = "charlie three\n\ndelta four\n\n";
    screen.writing.think(thought);
    screen.writing.say(&ui, reply);
    highlight_text(&mut screen, "bravo two");
    let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    let highlighted = rows(&mut screen);

    screen.writing.say(&ui, more);
    assert_eq!(rows(&mut screen), highlighted);
    let message = json!({"role": "assistant", "content": format!("{reply}{more}"),
                         "reasoning_content": thought});
    store.append_message(&session, &message).unwrap();
    screen.sync();
    assert_eq!(rows(&mut screen), highlighted);
    screen.frame(60, 3, Vec::new());
    assert_eq!(
        rows(&mut screen),
        highlighted,
        "a shorter window loses nothing"
    );
    let copied = screen.key(ctrl_c, false);
    assert_eq!(copied, Outcome::Copied("bravo two".into()));
    assert!(shows(&mut screen, "delta four"), "it follows the end again");

    highlight_text(&mut screen, "bravo two");
    screen.writing.say(&ui, &"later\n\n".repeat(20));
    rows(&mut screen);
    screen.mouse(at(MouseEventKind::ScrollUp, 5, 5));
    assert!(
        shows(&mut screen, "bravo two"),
        "scrolling starts from there"
    );
}

#[test]
fn opening_a_step_near_the_top_keeps_it_in_view() {
    let (store, session) = store();
    for n in 1..=4 {
        say(&store, &session, "user", &format!("question {n}"));
        let thought: Vec<String> = (1..=6).map(|l| format!("idea {n} {l}")).collect();
        let message = json!({"role": "assistant",
                             "content": format!("reply {n} a\n\nreply {n} b\n\nreply {n} c"),
                             "reasoning_content": thought.join("\n")});
        store.append_message(&session, &message).unwrap();
    }
    let mut screen = screen(&store, &session);
    let (row, column) = cell(&mut screen, "thought");
    click(&mut screen, row, column);
    assert!(shows(&mut screen, "▾ thought"));
}

#[test]
fn clicking_a_reply_longer_than_the_window_keeps_the_place() {
    let (_, _, mut screen) = long_chat();
    let before = rows(&mut screen);
    click(&mut screen, 6, 10);
    assert_eq!(rows(&mut screen), before);
    screen.writing.say(&Ui::plain(), "more to say");
    assert!(
        shows(&mut screen, "more to say"),
        "it still follows the end"
    );
}

#[test]
fn a_drag_past_the_edge_selects_more_than_the_window_shows() {
    let (_, _, mut screen) = long_chat();
    let (row, column) = cell(&mut screen, "answer 3 line 19");
    let left = MouseButton::Left;
    screen.mouse(at(MouseEventKind::Down(left), row, column + 15));
    screen.mouse(at(MouseEventKind::Drag(left), 0, column));
    assert!(screen.drag_pulls(), "held there, it goes on by itself");
    for _ in 0..40 {
        screen.drag_on();
    }
    screen.mouse(at(MouseEventKind::Up(left), 0, column));
    assert!(!screen.drag_pulls());
    let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    let Outcome::Copied(text) = screen.key(ctrl_c, false) else {
        panic!("nothing was copied");
    };
    for line in 1..=18 {
        assert!(text.contains(&format!("answer 3 line {line}\n")), "{text}");
    }
    assert!(text.ends_with("answer 3 line 19"), "{text}");
    assert!(shows(&mut screen, "answer 1"), "the window stays there");
}

#[test]
fn a_drag_below_the_window_scrolls_down_and_the_wheel_extends_it() {
    let (_, _, mut screen) = long_chat();
    top(&mut screen);
    screen.doc().scroll_to_start();
    let (row, column) = cell(&mut screen, "answer 1 line 2");
    let left = MouseButton::Left;
    screen.mouse(at(MouseEventKind::Down(left), row, column));
    screen.mouse(at(MouseEventKind::Drag(left), 13, column + 40));
    screen.drag_on();
    screen.mouse(at(MouseEventKind::ScrollDown, 11, column + 40));
    screen.mouse(at(MouseEventKind::Up(left), 11, column + 40));
    let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    let Outcome::Copied(text) = screen.key(ctrl_c, false) else {
        panic!("nothing was copied");
    };
    assert!(text.starts_with("answer 1 line 2\n"), "{text}");
    assert!(text.contains("answer 1 line 15"), "{text}");
}

#[test]
fn a_double_click_takes_a_word_and_a_third_the_line() {
    let (store, session) = store();
    say(&store, &session, "user", "see src/main.rs for it");
    let mut screen = screen(&store, &session);
    let (row, column) = cell(&mut screen, "main.rs");
    let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    click(&mut screen, row, column);
    click(&mut screen, row, column);
    let copied = screen.key(ctrl_c, false);
    assert_eq!(copied, Outcome::Copied("src/main.rs".into()));
    click(&mut screen, row, column);
    let copied = screen.key(ctrl_c, false);
    assert_eq!(copied, Outcome::Copied("❯ see src/main.rs for it".into()));
}

#[test]
fn stepping_out_prints_each_message_into_the_terminal_once() {
    let (store, session) = store();
    say(&store, &session, "user", "first question");
    let mut screen = screen(&store, &session);
    let shown = screen.step_out(60);
    let (left, printed) = shown.split_once("first question").unwrap();
    assert!(left.contains(LEAVE), "{left:?}");
    assert!(printed.contains("any key goes back"), "{printed:?}");
    assert!(screen.stepped_out());
    assert!(screen.step_back().contains(ENTER));
    assert!(!screen.stepped_out());

    say(&store, &session, "assistant", "second answer");
    screen.sync();
    let shown = screen.step_out(60);
    assert!(!shown.contains("first question") && shown.contains("second answer"));
    screen.step_back();
    assert!(screen.parting_rows().is_empty(), "all of it is there");
    screen.doc().set_detail(Detail::All);
    let again = screen.parting_rows().join("\n");
    assert!(again.contains("first question"), "another level is news");
}

#[test]
fn a_picture_takes_its_rows_and_a_missing_one_says_where_it_was() {
    use crate::graphics::Protocol;
    pictures::PROTOCOL.with(|p| p.set(Protocol::Kitty));
    let dir = tempfile::tempdir().unwrap();
    image::RgbImage::new(40, 40)
        .save(dir.path().join("ox.png"))
        .unwrap();
    let store = Arc::new(HistoryStore::open_in_memory().unwrap());
    let meta = SessionMeta {
        workspace: dir.path().display().to_string(),
        ..SessionMeta::default()
    };
    let session = store.create_session(&meta).unwrap();
    let part = |url: &str| json!({"type": "image_url", "image_url": {"url": url}});
    let content = json!([{"type": "text", "text": "look"}, part("ox.png"), part("gone.png")]);
    let message = json!({"role": "user", "content": content});
    store.append_message(&session, &message).unwrap();
    let mut screen = screen(&store, &session);
    let drawn = screen.frame(60, 14, Vec::new());
    let part_of = drawn.iter().filter(|r| pictures::is_part(r));
    assert_eq!(part_of.count(), 8, "{drawn:?}");
    assert!(shows(&mut screen, "[image: gone.png]"));

    let left = MouseButton::Left;
    screen.mouse(at(MouseEventKind::Down(left), 0, 0));
    screen.mouse(at(MouseEventKind::Drag(left), 11, 50));
    let drawn = screen.frame(60, 14, Vec::new());
    let part_of = drawn.iter().filter(|r| pictures::is_part(r));
    assert_eq!(part_of.count(), 8, "a selection leaves it in view");
    let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    let Outcome::Copied(text) = screen.key(ctrl_c, false) else {
        panic!("nothing was copied");
    };
    assert_eq!(text.matches("ox.png").count(), 1, "{text}");
}

#[test]
fn a_double_click_during_a_turn_keeps_the_whole_word() {
    let (store, session) = store();
    say(&store, &session, "user", "see src/main.rs for it");
    let mut screen = screen(&store, &session);
    let (row, column) = cell(&mut screen, "main.rs");
    click(&mut screen, row, column);
    click(&mut screen, row, column);
    screen.drag_on();
    let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    let copied = screen.key(ctrl_c, false);
    assert_eq!(copied, Outcome::Copied("src/main.rs".into()));
}

#[test]
fn finding_goes_to_the_match_inside_the_item_it_starts_on() {
    let (store, session) = store();
    let lines: Vec<String> = (1..=40).map(|l| format!("- line {l} of it")).collect();
    say(&store, &session, "assistant", &lines.join("\n"));
    let mut screen = screen(&store, &session);
    rows(&mut screen);
    press_ctrl(&mut screen, 'f');
    for c in "line 3 of".chars() {
        press(&mut screen, KeyCode::Char(c));
    }
    assert!(shows(&mut screen, "line 3 of it"));
}

#[test]
fn agents_with_alike_prompts_each_get_their_own_conversation() {
    let (store, session) = store();
    let agents = json!({"agents": [{"name": "a", "prompt": "scan"},
                                   {"name": "b", "prompt": "scan tests"}]});
    let call = json!({"id": "x", "type": "function",
                      "function": {"name": "spawn_agents", "arguments": agents.to_string()}});
    let message = json!({"role": "assistant", "tool_calls": [call]});
    store.append_message(&session, &message).unwrap();
    let meta = SessionMeta {
        parent_session: session.clone(),
        ..SessionMeta::default()
    };
    for prompt in ["scan tests", "scan"] {
        let agent = store.create_session(&meta).unwrap();
        say(&store, &agent, "user", prompt);
        say(&store, &agent, "assistant", &format!("did {prompt}."));
    }
    let mut screen = screen(&store, &session);
    let links = screen.views[0].agents.values().next().unwrap().clone();
    let asked = |n: usize| {
        let all = store.stored_messages_after(&links[n].session, -1).unwrap();
        all[0].message["content"].clone()
    };
    assert_eq!((links[0].name.as_str(), asked(0)), ("a", json!("scan")));
    assert_eq!(asked(1), json!("scan tests"));
    assert!(shows(&mut screen, "b  2 messages · done"));
}

#[test]
fn trouble_reading_the_history_is_said_once() {
    let (store, session) = store();
    let mut screen = screen(&store, &session);
    store
        .append_raw_message(&session, "user", None, "not json")
        .unwrap();
    screen.sync();
    screen.sync();
    let rows = rows(&mut screen);
    let said = rows.iter().filter(|r| r.contains("can't be read"));
    assert_eq!(said.count(), 1, "{rows:?}");
}

#[test]
fn what_the_terminal_showed_at_the_start_is_seen_here_but_not_printed_again() {
    let (store, session) = store();
    say(&store, &session, "user", "from before");
    let mut screen = screen(&store, &session);
    screen.doc().note_again(vec!["  approvals are OFF".into()]);
    assert!(shows(&mut screen, "approvals are OFF"));
    let printed = screen.parting_rows().join("\n");
    assert!(printed.contains("from before") && !printed.contains("OFF"));
}

#[test]
fn the_region_is_reset_before_the_terminals_own_cursor_comes_back() {
    let (region, screen) = (LEAVE.find("\x1b[r"), LEAVE.find("\x1b[?1049l"));
    assert!(region.is_some() && region < screen);
    assert!(!RESTORE.contains("\x1b[r"));
}

#[tokio::test]
async fn each_interrupt_goes_to_the_command_that_takes_it() {
    PASSES_INTERRUPTS.store(true, Ordering::Relaxed);
    let mut taken = TakesInterrupts::new();
    assert!(pass_interrupt());
    taken.next().await;
    assert!(pass_interrupt());
    taken.next().await;
}

fn child(prompt: &str, record: Option<Value>) -> ChildSession {
    ChildSession {
        id: prompt.into(),
        messages: 2,
        first_prompt: Some(json!({"role": "user", "content": prompt})),
        last_message: Some(json!({"role": "assistant", "content": "well"})),
        record,
    }
}

#[test]
fn an_exact_prompt_beats_a_matching_label() {
    let record = json!({"label": "scout", "status": "partial"});
    let labeled = Agent::new(child("scan tests", Some(record)), &[]);
    let exact = Agent::new(child("scan", None), &[]);
    assert!(exact.fits("scout", "scan") < labeled.fits("scout", "scan"));
    assert_eq!(labeled.fits("other", "scan tests"), None);
    assert_eq!(labeled.state(true), "stopped early", "an older record");
    let broken = Agent::new(child("scan", Some(json!({"label": 1}))), &[]);
    assert_ne!(broken.state(true), "done");
}

#[test]
fn an_agents_unreadable_history_is_said_in_its_own_conversation() {
    let (store, session) = store();
    say(&store, &session, "user", "hello");
    let agent = store.create_session(&SessionMeta::default()).unwrap();
    let mut screen = screen(&store, &session);
    screen.enter_agent(AgentLink {
        session: agent.clone(),
        name: "scout".into(),
        messages: 0,
        state: "done",
    });
    store
        .append_raw_message(&agent, "user", None, "not json")
        .unwrap();
    screen.sync();
    assert!(shows(&mut screen, "can't be read"));
    screen.leave_agent();
    assert!(!shows(&mut screen, "can't be read"));
}

#[test]
fn clicking_web_links_uses_the_display_column_and_dragging_only_copies() {
    for native in [true, false] {
        let (store, session) = store();
        say(
            &store,
            &session,
            "assistant",
            "界 [guide](https://example.org/a) and https://example.org/b.",
        );
        let mut screen = Screen::new(Ui::plain().with_hyperlinks(native), store, &session, "");
        let drawn = screen.frame(80, 12, vec![]);
        let (row, line) = drawn
            .iter()
            .enumerate()
            .find(|(_, l)| l.contains("guide"))
            .unwrap();
        let line = doc::plain(line);
        let row = row as u16;
        let left = MouseButton::Left;
        for (word, url) in [
            ("guide", "https://example.org/a"),
            ("example.org/b", "https://example.org/b"),
        ] {
            let col = crate::width::str_width(line.split_once(word).unwrap().0) as u16;
            screen.mouse(at(MouseEventKind::Down(left), row, col));
            assert_eq!(
                screen.mouse(at(MouseEventKind::Up(left), row, col)),
                Outcome::OpenUrl(url.into())
            );
        }
        let col = crate::width::str_width(line.split_once("guide").unwrap().0) as u16;
        screen.mouse(at(MouseEventKind::Down(left), row, col));
        screen.mouse(at(MouseEventKind::Drag(left), row, col + 4));
        assert_eq!(
            screen.mouse(at(MouseEventKind::Up(left), row, col + 4)),
            Outcome::Copied("guide".into())
        );
    }
}
