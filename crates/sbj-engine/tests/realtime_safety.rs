//! Enforces the core real-time rule: `Renderer::process` never allocates or
//! frees memory. A counting global allocator flags any heap activity on the
//! thread while it is inside `process`.
//!
//! This file is its own test binary, so the custom allocator does not affect
//! other tests.

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};

use common::*;
use sbj_engine::{Clip, LoopCount, Marker, MarkerAction, PlayerId, Renderer, Timeline};

const P: PlayerId = PlayerId(0);

struct GuardedAlloc;

static VIOLATIONS: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static IN_AUDIO_CALLBACK: Cell<bool> = const { Cell::new(false) };
}

fn flag() {
    if IN_AUDIO_CALLBACK.try_with(Cell::get).unwrap_or(false) {
        VIOLATIONS.fetch_add(1, Ordering::SeqCst);
    }
}

// SAFETY: forwards to the system allocator unchanged; only adds counting.
unsafe impl GlobalAlloc for GuardedAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        flag();
        // SAFETY: forwarded contract.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        flag();
        // SAFETY: forwarded contract.
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        flag();
        // SAFETY: forwarded contract.
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        flag();
        // SAFETY: forwarded contract.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOC: GuardedAlloc = GuardedAlloc;

fn guarded_process(r: &mut Renderer, buf: &mut [f32]) {
    IN_AUDIO_CALLBACK.with(|f| f.set(true));
    r.process(buf);
    IN_AUDIO_CALLBACK.with(|f| f.set(false));
}

#[test]
fn process_never_allocates_or_frees() {
    let busy = Timeline::builder(RATE)
        .clip(Clip::new(ramp_buffer(10_000)))
        .clip(Clip::new(ramp_buffer(5_000)).at(2_000))
        .marker(Marker::new(
            1,
            3_000,
            MarkerAction::Loop {
                to: 1_000,
                count: LoopCount::Times(3),
            },
        ))
        .marker(Marker::new(2, 6_000, MarkerAction::Jump { to: 8_000 }))
        .marker(Marker::new(3, 9_000, MarkerAction::FadeOut { length: 500 }))
        .build()
        .unwrap();

    let mut config = sbj_engine::EngineConfig::new(RATE, 2);
    config.declick_frames = 64; // exercise crossfades and stop fades
    let (mut c, mut r) = sbj_engine::Engine::create(config).unwrap();
    // Mix of device block sizes, including one larger than the engine's
    // internal mix block so the splitting path is covered.
    let mut buf = vec![0.0f32; 2048 * 2];

    // Exercise every command path, including swapping timelines while
    // playing (the old timeline must be freed on this thread, not in
    // `process`).
    c.load(P, busy.clone()).unwrap();
    c.set_master_gain(0.8).unwrap();
    c.play(P).unwrap();
    for i in 0..200 {
        match i {
            20 => c.seek(P, 500).unwrap(),
            40 => c.pause(P).unwrap(),
            45 => c.play(P).unwrap(),
            60 => c.load(P, busy.clone()).unwrap(),
            61 => c.play(P).unwrap(),
            100 => c.fade_out_and_stop(P, 1_000).unwrap(),
            120 => c.play(P).unwrap(),
            130 => {
                c.load(PlayerId(3), busy.clone()).unwrap();
                c.set_player_gain(PlayerId(3), 0.5).unwrap();
                c.restart(PlayerId(3)).unwrap();
                c.restart(P).unwrap();
            }
            140 => c.stop_all(2_000).unwrap(),
            145 => c.restart(PlayerId(3)).unwrap(),
            150 => c.stop(P).unwrap(),
            160 => c.unload(PlayerId(3)).unwrap(),
            170 => {
                c.set_route(P, 1, 1).unwrap();
                c.restart(P).unwrap();
                c.set_player_gain_over(P, 0.2, 5_000).unwrap();
                c.release(P).unwrap();
            }
            175 => {
                // EQ, the duck bus (gain and sweeping low-pass) and a
                // styled Stop All that sweeps a filter without fading.
                c.set_player_eq(
                    P,
                    Some(sbj_engine::Eq {
                        low_db: -6.0,
                        mid_db: 3.0,
                        high_db: -3.0,
                        ..sbj_engine::Eq::default()
                    }),
                )
                .unwrap();
                c.set_duckable(PlayerId(3), false).unwrap();
                c.load(PlayerId(3), busy.clone()).unwrap();
                c.restart(PlayerId(3)).unwrap();
                c.set_duck(0.25, Some(400.0), 3_000).unwrap();
            }
            185 => {
                c.set_duck(1.0, None, 3_000).unwrap();
                c.stop_all_styled(3_000, false, Some(300.0)).unwrap();
            }
            190 => {
                c.restart(P).unwrap();
                c.set_player_eq(P, None).unwrap();
                c.stop_all_styled(2_000, true, Some(500.0)).unwrap();
            }
            _ => {}
        }
        let frames = [256, 2048, 1, 333][i % 4];
        guarded_process(&mut r, &mut buf[..frames * 2]);
        while c.poll_event().is_some() {}
    }

    assert_eq!(VIOLATIONS.load(Ordering::SeqCst), 0);
    assert_eq!(c.leaked_garbage(), 0);
    assert_eq!(c.dropped_events(), 0);
}

#[test]
fn cross_player_and_level_markers_never_allocate() {
    // Pad 0 starts pad 1 and pad 2, stops pad 1, ramps its own level and
    // reports a Notify marker, on a loop so the paths run many times.
    let source = Timeline::builder(RATE)
        .clip(Clip::new(ramp_buffer(4_000)))
        .marker(Marker::new(
            1,
            500,
            MarkerAction::Start {
                player: PlayerId(1),
                fade_in: 100,
            },
        ))
        .marker(Marker::new(
            2,
            500,
            MarkerAction::Start {
                player: PlayerId(2),
                fade_in: 0,
            },
        ))
        .marker(Marker::new(
            3,
            1_500,
            MarkerAction::StopPlayer {
                player: PlayerId(1),
                fade: 0,
            },
        ))
        .marker(Marker::new(
            4,
            2_000,
            MarkerAction::StopPlayer {
                player: PlayerId(2),
                fade: 300,
            },
        ))
        .marker(Marker::new(
            5,
            2_500,
            MarkerAction::Level {
                gain: 0.25,
                length: 200,
            },
        ))
        .marker(Marker::new(6, 3_000, MarkerAction::Notify))
        .marker(Marker::new(
            7,
            3_500,
            MarkerAction::Loop {
                to: 0,
                count: LoopCount::Infinite,
            },
        ))
        .build()
        .unwrap();
    let target = Timeline::builder(RATE)
        .clip(Clip::new(ramp_buffer(3_000)))
        .marker(Marker::new(
            1,
            700,
            MarkerAction::Start {
                player: PlayerId(3),
                fade_in: 0,
            },
        ))
        .build()
        .unwrap();

    let mut config = sbj_engine::EngineConfig::new(RATE, 2);
    config.declick_frames = 64;
    let (mut c, mut r) = sbj_engine::Engine::create(config).unwrap();
    c.load(P, source).unwrap();
    c.load(PlayerId(1), target.clone()).unwrap();
    c.load(PlayerId(2), target.clone()).unwrap();
    c.load(PlayerId(3), target).unwrap();
    c.play(P).unwrap();
    let mut buf = vec![0.0f32; 2048 * 2];
    for i in 0..300 {
        let frames = [256, 2048, 1, 333, 64][i % 5];
        guarded_process(&mut r, &mut buf[..frames * 2]);
        while c.poll_event().is_some() {}
    }
    assert_eq!(VIOLATIONS.load(Ordering::SeqCst), 0);
    assert_eq!(c.dropped_events(), 0);
}
