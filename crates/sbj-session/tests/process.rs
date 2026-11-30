//! Tempo, Fit To Time, reverb and AutoLoop Tail on pads.

mod common;

use common::*;
use sbj_backend::offline::OfflineBackend;
use sbj_engine::AudioBuffer;
use sbj_session::{ActionDoc, ActionKind, CueDoc, MarkerDoc, ReverbDoc, Session, Show, Sound};

fn sine(seconds: f32) -> Sound {
    let data = (0..(seconds * 48_000.0) as usize)
        .map(|i| (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48_000.0).sin() * 0.5)
        .collect();
    Sound::from_buffer(AudioBuffer::from_interleaved(48_000, 1, data).unwrap(), &[]).unwrap()
}

fn setup() -> (OfflineBackend, Session<OfflineBackend>) {
    let backend = two_devices();
    let mut s = session(&backend);
    s.add_sound("tone".into(), sine(2.0));
    (backend, s)
}

fn duration(s: &Session<OfflineBackend>, slot: u32) -> f64 {
    s.cue_state(slot).unwrap().duration_seconds
}

#[test]
fn tempo_and_fit_to_time_change_the_length() {
    let (_b, mut s) = setup();
    let mut cue = CueDoc::simple(0, "Tone", "tone");
    s.set_cue(cue.clone()).unwrap();
    assert!((duration(&s, 0) - 2.0).abs() < 0.01);

    cue.tempo = Some(1.25);
    s.set_cue(cue.clone()).unwrap();
    assert!((duration(&s, 0) - 1.6).abs() < 0.01, "{}", duration(&s, 0));
    assert!((s.cue_speed(0) - 1.25).abs() < 1e-9);

    // Fit To Time wins over tempo.
    cue.fit_seconds = Some(2.5);
    s.set_cue(cue.clone()).unwrap();
    assert!((duration(&s, 0) - 2.5).abs() < 0.01, "{}", duration(&s, 0));
    assert!((s.cue_speed(0) - 0.8).abs() < 1e-3);

    // Too far: clamped, with a problem saying so.
    cue.fit_seconds = Some(0.2);
    s.set_cue(cue.clone()).unwrap();
    assert!((duration(&s, 0) - 1.0).abs() < 0.01, "clamped to 2×");
    assert!(
        s.problems()
            .iter()
            .any(|p| p.slot == 0 && p.message.contains("can't fit")),
        "{:?}",
        s.problems()
    );

    // Back to normal.
    cue.fit_seconds = None;
    cue.tempo = None;
    s.set_cue(cue).unwrap();
    assert!((duration(&s, 0) - 2.0).abs() < 0.01);
    assert!(s.problems().iter().all(|p| p.slot != 0));
}

#[test]
fn markers_move_with_the_tempo() {
    let (_b, mut s) = setup();
    let mut cue = CueDoc::simple(0, "Tone", "tone");
    // Stop at 1 s of the original.
    cue.markers.push(MarkerDoc {
        id: 1,
        name: "End".into(),
        time: 1.0,
        action: ActionDoc::new(ActionKind::Stop),
    });
    cue.tempo = Some(2.0);
    s.set_cue(cue).unwrap();
    s.fire_cue(0).unwrap();
    // At double speed that's 0.5 s in: still playing at 0.45 s, stopped by 0.55 s.
    pull(&mut s, 0, 21_600);
    assert!(s.cue_state(0).unwrap().playing);
    pull(&mut s, 0, 4_800);
    assert!(!s.cue_state(0).unwrap().playing);
}

#[test]
fn reverb_adds_a_tail_and_everything_saves() {
    let (_b, mut s) = setup();
    let mut cue = CueDoc::simple(0, "Tone", "tone");
    cue.reverb = Some(ReverbDoc {
        mix: 0.3,
        size: 0.5,
    });
    cue.tempo = Some(1.1);
    s.set_cue(cue).unwrap();
    assert!(duration(&s, 0) > 2.0 / 1.1 + 0.5, "{}", duration(&s, 0));
    let back = Show::from_json(&s.show().to_json()).unwrap();
    let saved = back.cue(0).unwrap();
    assert_eq!(
        saved.reverb,
        Some(ReverbDoc {
            mix: 0.3,
            size: 0.5
        })
    );
    assert_eq!(saved.tempo, Some(1.1));
}

/// Four plucked notes of 0.25 s, repeated for `seconds`, the last 4 s
/// fading out.
fn riff(seconds: f32) -> Sound {
    let rate = 48_000.0;
    let notes = [220.0f32, 330.0, 277.0, 440.0];
    let total = (seconds * rate) as usize;
    let fade_from = ((seconds - 4.0) * rate) as usize;
    let data = (0..total)
        .map(|i| {
            let t = i as f32 / rate;
            let within = (t % 0.25) / 0.25;
            let fade = if i > fade_from {
                1.0 - (i - fade_from) as f32 / (total - fade_from) as f32
            } else {
                1.0
            };
            (2.0 * std::f32::consts::PI * notes[((t / 0.25) as usize) % 4] * t).sin()
                * 0.5
                * (1.0 - within).powi(2)
                * fade
        })
        .collect();
    Sound::from_buffer(AudioBuffer::from_interleaved(48_000, 1, data).unwrap(), &[]).unwrap()
}

#[test]
fn autoloop_tail_suggests_a_loop_before_the_fade() {
    let (_b, mut s) = setup();
    s.add_sound("riff".into(), riff(24.0));
    s.set_cue(CueDoc::simple(0, "Riff", "riff")).unwrap();
    let found = s.autoloop_tail(0, 15.0).unwrap().expect("a loop");
    assert!(found.end <= 20.5 && found.start >= 8.9, "{found:?}");
    assert!(found.end - found.start >= 8.0, "{found:?}");
    assert!(found.score > 0.9);

    // A steady tone has no rhythm to loop on; empty pads are errors.
    s.set_cue(CueDoc::simple(1, "Tone", "tone")).unwrap();
    assert!(s.autoloop_tail(1, 15.0).unwrap().is_none());
    assert!(s.autoloop_tail(9, 15.0).is_err());
}
