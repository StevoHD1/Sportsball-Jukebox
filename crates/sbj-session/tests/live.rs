//! The Duck button (tap toggles, hold is push-to-talk; MIDI, OSC and the
//! remote), Stop All styles, per-pad EQ, label pads and live settings.

mod common;

use std::time::Duration;

use common::*;
use sbj_backend::offline::OfflineBackend;
use sbj_session::control::{ControlMessage, LearnTarget, MidiMessage, OscArg};
use sbj_session::{
    CueDoc, DuckSettings, EqDoc, LiveSettings, MidiKind, MidiTrigger, PlayedStyle, Session,
    StopAllStyle,
};

fn setup() -> (OfflineBackend, Session<OfflineBackend>) {
    let backend = two_devices();
    let mut s = session(&backend);
    s.add_sound("a".into(), constant(0.5, 96_000));
    s.set_cue(CueDoc::simple(0, "Walk-up", "a")).unwrap();
    s.set_cue(CueDoc::simple(1, "Horn", "a")).unwrap();
    (backend, s)
}

/// Level of the last of `frames` frames pulled from output 0.
fn level(s: &mut Session<OfflineBackend>, frames: usize) -> f32 {
    *pull(s, 0, frames).last().unwrap()
}

fn duck_12db(s: &mut Session<OfflineBackend>) {
    s.set_live_settings(LiveSettings {
        duck: Some(DuckSettings {
            db: Some(-12.0),
            cutoff_hz: None,
            fade: 0.0,
        }),
        ..LiveSettings::default()
    })
    .unwrap();
}

#[test]
fn ducking_turns_everything_down_including_pads_fired_while_ducked() {
    let (_b, mut s) = setup();
    duck_12db(&mut s);
    s.fire_cue(0).unwrap();
    assert!((level(&mut s, 256) - 0.5).abs() < 1e-3);

    s.set_duck(true);
    assert!(s.duck_active());
    let ducked = level(&mut s, 256);
    assert!((ducked - 0.5 * 0.251).abs() < 2e-3, "{ducked}");

    // Fired while ducked: ducked too (both pads: 2 × 0.5 × −12 dB).
    s.fire_cue(1).unwrap();
    let both = level(&mut s, 256);
    assert!((both - 1.0 * 0.251).abs() < 3e-3, "{both}");

    s.set_duck(false);
    assert!((level(&mut s, 256) - 1.0).abs() < 1e-3);
}

#[test]
fn a_tap_toggles_and_a_hold_is_push_to_talk() {
    let (_b, mut s) = setup();
    // Tap: stays on.
    s.duck_press();
    s.duck_release_after(Duration::from_millis(100));
    assert!(s.duck_active());
    // Tap again: off.
    s.duck_press();
    assert!(s.duck_active());
    s.duck_release_after(Duration::from_millis(100));
    assert!(!s.duck_active());
    // Hold: on while held, off when let go.
    s.duck_press();
    assert!(s.duck_active());
    s.duck_release_after(Duration::from_millis(800));
    assert!(!s.duck_active());
    // A release with no press does nothing.
    s.duck_release_after(Duration::from_millis(800));
    assert!(!s.duck_active());
}

#[test]
fn the_duck_button_works_from_midi_osc_and_the_remote() {
    let (_b, mut s) = setup();
    s.start_learning(LearnTarget::Duck).unwrap();
    s.handle_control(ControlMessage::Midi(
        MidiMessage::parse(&[0x90, 40, 100]).unwrap(),
    ));
    assert_eq!(
        s.show().controls.duck,
        Some(MidiTrigger {
            kind: MidiKind::Note,
            number: 40,
            channel: Some(1)
        })
    );
    // Note on, note off straight away: a tap, so it stays on.
    s.handle_control(ControlMessage::Midi(
        MidiMessage::parse(&[0x90, 40, 100]).unwrap(),
    ));
    assert!(s.duck_active());
    let off = MidiMessage::parse_release(&[0x80, 40, 0]).unwrap();
    s.handle_control(ControlMessage::MidiRelease(off));
    assert!(s.duck_active(), "a tap toggles on");
    // Held (note-off after the tap time): push to talk.
    s.set_duck(false);
    s.handle_control(ControlMessage::Midi(
        MidiMessage::parse(&[0x90, 40, 100]).unwrap(),
    ));
    std::thread::sleep(sbj_session::DUCK_TAP + Duration::from_millis(50));
    s.handle_control(ControlMessage::MidiRelease(
        MidiMessage::parse_release(&[0x90, 40, 0]).unwrap(),
    ));
    assert!(!s.duck_active(), "a hold ends when let go");
    assert!(MidiMessage::parse_release(&[0x90, 40, 100]).is_none());
    assert!(MidiMessage::parse_release(&[0xB0, 7, 0]).is_some());

    // OSC: 1 presses, 0 releases; no argument toggles.
    let osc = |address: &str, args: Vec<OscArg>| ControlMessage::Osc {
        address: address.into(),
        args,
    };
    s.handle_control(osc("/sbj/duck", vec![]));
    assert!(s.duck_active());
    s.handle_control(osc("/sbj/duck/off", vec![]));
    assert!(!s.duck_active());
    s.handle_control(osc("/sbj/duck", vec![OscArg::Int(1)]));
    assert!(s.duck_active());

    // Remote.
    s.set_duck(false);
    let state = s.handle_remote("POST", "/api/duck").unwrap();
    assert_eq!(state["duck"], true);
    s.handle_remote("POST", "/api/duck/press").unwrap();
    s.handle_remote("POST", "/api/duck/release").unwrap();
    assert!(!s.duck_active(), "already on: a tap turns it off");
}

#[test]
fn stop_all_can_muffle_without_fading_then_stops() {
    let (_b, mut s) = setup();
    s.set_live_settings(LiveSettings {
        stop_all_style: Some(StopAllStyle {
            volume: false,
            cutoff_hz: Some(200.0),
        }),
        ..LiveSettings::default()
    })
    .unwrap();
    s.fire_cue(0).unwrap();
    pull(&mut s, 0, 256);
    s.stop_all(0.1).unwrap();
    // A constant (DC) signal goes straight through a low-pass: not faded.
    let during = level(&mut s, 2_400);
    assert!((during - 0.5).abs() < 0.02, "{during}");
    pull(&mut s, 0, 4_000);
    assert!(!s.cue_state(0).unwrap().playing, "stopped at the end");
}

#[test]
fn a_pads_eq_applies_and_saves() {
    let (_b, mut s) = setup();
    let mut cue = CueDoc::simple(0, "Bass cut", "a");
    cue.eq = Some(EqDoc {
        low_db: -12.0,
        ..EqDoc::default()
    });
    s.set_cue(cue).unwrap();
    s.fire_cue(0).unwrap();
    // DC sits in the low shelf: about 12 dB down once settled.
    let out = level(&mut s, 24_000);
    assert!((out - 0.5 * 0.251).abs() < 0.01, "{out}");
    let back = sbj_session::Show::from_json(&s.show().to_json()).unwrap();
    assert_eq!(back.cue(0).unwrap().eq.unwrap().low_db, -12.0);
}

#[test]
fn label_pads_do_nothing_and_have_no_problems() {
    let (_b, mut s) = setup();
    let mut label = CueDoc::simple(5, "WALK-UPS", "");
    label.clips.clear();
    label.label = true;
    label.text_color = Some("#ffffff".into());
    s.set_cue(label).unwrap();
    s.fire_cue(5).unwrap();
    assert!(!s.cue_state(5).unwrap().playing);
    assert!(
        s.problems().iter().all(|p| p.slot != 5),
        "{:?}",
        s.problems()
    );
    let state = s.remote_state();
    let pad = state["pads"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["slot"] == 5)
        .unwrap();
    assert_eq!(pad["label"], true);
    assert_eq!(pad["title"], "WALK-UPS");
}

#[test]
fn live_settings_are_cleaned_up_and_saved() {
    let (_b, mut s) = setup();
    let settings: LiveSettings = serde_json::from_str(
        r#"{"played_style": "dim", "text_color": " #ffffff ", "duck": {"db": -100, "cutoff_hz": 5, "fade": 99},
            "space_action": "duck", "stop_all_key": "f1", "duck_key": null}"#,
    )
    .unwrap();
    s.set_live_settings(settings).unwrap();
    let show = s.show();
    assert_eq!(show.effective_played_style(), PlayedStyle::Dim);
    assert_eq!(show.text_color.as_deref(), Some("#ffffff"));
    assert_eq!(show.duck.db, Some(-60.0));
    assert_eq!(show.duck.cutoff_hz, Some(80.0));
    assert!((show.duck.fade - 10.0).abs() < 1e-9);
    assert_eq!(show.controls.stop_all_key.as_deref(), Some("f1"));
    let back = sbj_session::Show::from_json(&show.to_json()).unwrap();
    assert_eq!(back.space_action, sbj_session::SpaceAction::Duck);

    // Dim marks pads as played when they fire (like a played colour).
    s.fire_cue(0).unwrap();
    assert!(s.played().contains(&0));

    // Old shows: a played colour means the colour style.
    let old = sbj_session::Show {
        played_color: Some("#333333".into()),
        ..sbj_session::Show::default()
    };
    assert_eq!(old.effective_played_style(), PlayedStyle::Color);
    assert_eq!(
        sbj_session::Show::default().effective_played_style(),
        PlayedStyle::Off
    );
}

#[test]
fn pause_last_pauses_and_carries_on() {
    let (_b, mut s) = setup();
    s.fire_cue(0).unwrap();
    pull(&mut s, 0, 1_000);
    assert_eq!(s.pause_last().unwrap(), Some((0, true)));
    pull(&mut s, 0, 64);
    assert!(!s.cue_state(0).unwrap().playing);
    let at = s.cue_state(0).unwrap().position_seconds;
    assert!(
        pull(&mut s, 0, 100).iter().all(|&x| x == 0.0),
        "silent while paused"
    );
    assert_eq!(s.paused_pad(), Some(0));
    assert_eq!(s.pause_last().unwrap(), Some((0, false)));
    pull(&mut s, 0, 1);
    let state = s.cue_state(0).unwrap();
    assert!(state.playing);
    assert!(
        (state.position_seconds - at).abs() < 0.01,
        "carried on from where it was"
    );
    assert_eq!(s.paused_pad(), None);
}
