use super::*;
use crossterm::event::KeyCode::*;

fn press(picker: &mut Picker, code: KeyCode) -> Action {
    picker.press(code)
}

#[test]
fn filter_keeps_picks_and_escape_goes_back_without_committing() {
    let mut picker = Picker::new(View::New);
    assert_eq!(press(&mut picker, Char('/')), Action::None);
    press(&mut picker, Char('b'));
    press(&mut picker, Char(' '));
    assert_eq!(picker.query, "b ");
    press(&mut picker, Enter);
    assert_eq!(press(&mut picker, Char(' ')), Action::Toggle);
    assert_eq!(press(&mut picker, Enter), Action::Review);
    picker.mode = Mode::Review;
    assert_eq!(press(&mut picker, Enter), Action::None);
    assert_eq!(press(&mut picker, Esc), Action::Back);
    assert_eq!(press(&mut picker, Char('y')), Action::Commit);
    picker.mode = Mode::Consent;
    assert_eq!(press(&mut picker, Enter), Action::None);
    assert_eq!(press(&mut picker, Char('y')), Action::Analyze);
}

#[test]
fn saved_actions_never_apply_to_incoming_notes() {
    let mut picker = Picker::new(View::New);
    assert_eq!(press(&mut picker, Char('f')), Action::None);
    picker.view = View::Saved;
    assert_eq!(press(&mut picker, Char('f')), Action::Forget);
    assert_eq!(press(&mut picker, Enter), Action::None);
    assert_eq!(press(&mut picker, Char(' ')), Action::None);
}

#[test]
fn preview_scroll_is_bounded_and_never_prints_control_codes() {
    let mut out = Vec::new();
    screen::row(&mut out, 0, 16, "hello\u{1b}[2J\nworld超長中文", false).unwrap();
    let mut terminal = vt100::Parser::new(3, 16, 0);
    terminal.process(&out);
    let text = terminal.screen().contents();
    assert!(text.trim_start().starts_with("hello[2J"));
    assert!(!text.contains('\n'));
}

#[test]
fn bulk_selection_affects_only_visible_notes() {
    let mut picker = Picker::new(View::New);
    picker.selected.push("hidden".into());
    assert_eq!(picker.press(Char('*')), Action::ToggleVisible);
    picker.toggle_visible(&["a", "b"]);
    assert_eq!(picker.selected, ["hidden", "a", "b"]);
    picker.toggle_visible(&["a", "b"]);
    assert_eq!(picker.selected, ["hidden"]);
    picker.view = View::Saved;
    assert_eq!(picker.press(Char('*')), Action::None);
}
