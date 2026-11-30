//! EQ, the duck bus (gain and low-pass, including players started while
//! ducked) and styled Stop All, rendered offline across block sizes.

mod common;

use std::sync::Arc;

use common::*;
use sbj_engine::{AudioBuffer, Clip, Eq, PlayerId, Timeline};

const P: PlayerId = PlayerId(0);
const Q: PlayerId = PlayerId(1);

fn sine(hz: f32, frames: usize) -> Arc<AudioBuffer> {
    let data = (0..frames)
        .map(|i| (2.0 * std::f32::consts::PI * hz * i as f32 / RATE as f32).sin() * 0.5)
        .collect();
    Arc::new(AudioBuffer::from_interleaved(RATE, 1, data).unwrap())
}

fn timeline(buffer: Arc<AudioBuffer>) -> Timeline {
    Timeline::builder(RATE)
        .clip(Clip::new(buffer))
        .build()
        .unwrap()
}

/// Peak level of the last `frames` of `out`.
fn peak(out: &[f32], frames: usize) -> f32 {
    out[out.len() - frames..]
        .iter()
        .fold(0.0, |m, s| m.max(s.abs()))
}

fn db(ratio: f32) -> f32 {
    20.0 * ratio.log10()
}

#[test]
fn eq_cuts_and_boosts_the_band_it_should() {
    for &block in BLOCK_SIZES {
        let (mut c, mut r) = engine(1);
        c.load(P, timeline(sine(60.0, RATE as usize))).unwrap();
        c.set_player_eq(
            P,
            Some(Eq {
                low_db: -12.0,
                ..Eq::default()
            }),
        )
        .unwrap();
        c.play(P).unwrap();
        let out = render(&mut r, 24_000, block);
        let level = db(peak(&out, 4_800) / 0.5);
        assert!(
            (-13.5..-10.0).contains(&level),
            "60 Hz with -12 dB low shelf: {level} dB"
        );

        // High band left alone: a 1 kHz tone through a low cut barely moves.
        let (mut c, mut r) = engine(1);
        c.load(P, timeline(sine(3_000.0, RATE as usize))).unwrap();
        c.set_player_eq(
            P,
            Some(Eq {
                low_db: -12.0,
                ..Eq::default()
            }),
        )
        .unwrap();
        c.play(P).unwrap();
        let out = render(&mut r, 24_000, block);
        let level = db(peak(&out, 4_800) / 0.5);
        assert!(level.abs() < 1.0, "3 kHz: {level} dB");
    }
}

#[test]
fn a_flat_eq_changes_nothing() {
    let (mut c, mut r) = engine(1);
    c.load(P, timeline(ramp_buffer(1_000))).unwrap();
    c.set_player_eq(P, Some(Eq::default())).unwrap();
    c.play(P).unwrap();
    assert_eq!(render(&mut r, 1_000, 64), ramp(0..1_000));
}

#[test]
fn ducking_turns_down_and_muffles_pads_but_not_previews() {
    for &block in BLOCK_SIZES {
        let (mut c, mut r) = engine(1);
        c.load(P, timeline(sine(5_000.0, RATE as usize * 2)))
            .unwrap();
        c.load(Q, timeline(sine(5_000.0, RATE as usize * 2)))
            .unwrap();
        c.set_duckable(Q, false).unwrap(); // a preview player
        c.play(P).unwrap();
        render(&mut r, 1_000, block);

        // -12 dB and a 500 Hz low-pass over 0.1 s on P only.
        c.set_duck(0.25, Some(500.0), 4_800).unwrap();
        let out = render(&mut r, 9_600, block);
        let level = db(peak(&out, 2_400) / 0.5);
        assert!(
            level < -30.0,
            "5 kHz through a ducked 500 Hz low-pass: {level} dB"
        );

        // Q isn't ducked.
        c.play(Q).unwrap();
        let both = render(&mut r, 4_800, block);
        assert!(peak(&both, 2_400) > 0.45, "preview at full level");
    }
}

#[test]
fn players_started_while_ducked_are_ducked_and_unducking_restores_them() {
    for &block in BLOCK_SIZES {
        let (mut c, mut r) = engine(1);
        c.load(P, timeline(sine(200.0, RATE as usize * 2))).unwrap();
        c.set_duck(0.25, None, 0).unwrap();
        render(&mut r, 100, block);
        c.play(P).unwrap(); // started while ducked
        let out = render(&mut r, 9_600, block);
        let level = db(peak(&out, 4_800) / 0.5);
        assert!(
            (-13.0..-11.0).contains(&level),
            "ducked by 12 dB: {level} dB"
        );

        c.set_duck(1.0, None, 2_400).unwrap();
        let out = render(&mut r, 9_600, block);
        let level = db(peak(&out, 4_800) / 0.5);
        assert!(level > -0.5, "back to full: {level} dB");
    }
}

#[test]
fn stop_all_can_sweep_a_filter_without_fading_then_stops() {
    for &block in BLOCK_SIZES {
        let (mut c, mut r) = engine(1);
        c.load(P, timeline(sine(5_000.0, RATE as usize * 2)))
            .unwrap();
        c.play(P).unwrap();
        render(&mut r, 500, block);
        // 0.2 s filter sweep to 300 Hz, no volume fade, then stop.
        c.stop_all_styled(9_600, false, Some(300.0)).unwrap();
        let out = render(&mut r, 9_000, block);
        let level = db(peak(&out, 1_000) / 0.5);
        assert!(level < -30.0, "swept down: {level} dB");
        assert!(c.is_playing(P), "not stopped before the end of the fade");
        render(&mut r, 2_000, block);
        assert!(!c.is_playing(P), "stopped after it");

        // The next start is unfiltered.
        c.restart(P).unwrap();
        let out = render(&mut r, 4_800, block);
        assert!(peak(&out, 2_400) > 0.45, "filter reset on restart");
    }
}

#[test]
fn stop_all_with_volume_and_filter_fades_and_stops() {
    let (mut c, mut r) = engine(1);
    c.load(P, timeline(sine(200.0, RATE as usize * 2))).unwrap();
    c.play(P).unwrap();
    render(&mut r, 500, 64);
    c.stop_all_styled(4_800, true, Some(300.0)).unwrap();
    let out = render(&mut r, 4_700, 64);
    assert!(peak(&out, 100) < 0.05, "faded: {}", peak(&out, 100));
    render(&mut r, 200, 64);
    assert!(!c.is_playing(P));
}
