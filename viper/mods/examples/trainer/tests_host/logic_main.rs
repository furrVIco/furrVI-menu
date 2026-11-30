//! Host test harness for the trainer's pure logic (the DLL links without the standard library, so
//! `cargo test` can't run there):
//!
//!     rustc --edition 2021 --test tests_host/logic_main.rs -o <dir>/trainer_logic_tests.exe

extern crate alloc;

#[path = "../src/gen_data.rs"]
#[allow(dead_code)]
mod gen_data;
#[path = "../src/logic.rs"]
#[allow(dead_code)]
mod logic;

#[test]
fn chaos_rounds_wait_for_the_stream_delay_only_when_chat_votes() {
    use logic::chaos_round_ms;
    assert_eq!(chaos_round_ms(30, false, 8), 30_000);
    assert_eq!(chaos_round_ms(30, true, 0), 30_000);
    assert_eq!(chaos_round_ms(30, true, 8), 38_000);
    assert_eq!(chaos_round_ms(10, true, 999), 40_000, "the delay is capped");
}

#[test]
fn vote_panel_bars_fill_with_each_options_share() {
    use logic::vote_panel_spec;
    let names = ["Teleport To Heaven", "Scooter Brothers", "Teleport To Waypoint"];
    let s = vote_panel_spec("Votes: 4   12s", &names, &[3, 1, 0], None);
    let lines: Vec<&str> = s.split(NL).collect();
    assert_eq!(lines[0], "Votes: 4   12s");
    assert_eq!(lines[1], format!("1 Teleport To Heaven{TAB}0.750"));
    assert_eq!(lines[2], format!("2 Scooter Brothers{TAB}0.250"));
    assert_eq!(lines[3], format!("3 Teleport To Waypoint{TAB}0.000"));
    // No votes yet: empty bars; the result of a vote nobody joined fills the winner's bar.
    assert!(vote_panel_spec("Votes: 0", &names, &[0, 0, 0], None).ends_with("0.000"));
    let r = vote_panel_spec("Chat picked: X", &names, &[0, 0, 0], Some(1));
    assert!(r.contains(&format!("> 2 Scooter Brothers{TAB}1.000")));
    // What the panel's Haxe code splits on: lines on newline, label and share on tab.
    for line in s.split(NL).skip(1) {
        let (label, share) = line.split_once(TAB).unwrap();
        assert!(!label.is_empty());
        let v: f32 = share.parse().unwrap();
        assert!((0.0..=1.0).contains(&v));
    }
}

const NL: char = 10u8 as char;
const TAB: char = 9u8 as char;
