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
fn a_rewound_conversation_is_read_again() {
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
    let mut screen = screen(&store, &session);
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
fn dragging_copies_exactly_what_it_covers() {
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
    let copied = screen.mouse(at(MouseEventKind::Up(button), row, left + 4));
    assert_eq!(copied, Outcome::Copied("world".into()));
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
