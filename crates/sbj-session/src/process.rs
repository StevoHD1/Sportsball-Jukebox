//! Tempo, Fit To Time and reverb for pads, and AutoLoop Tail.
//!
//! A processed pad's clips are first rendered as they'd play (offsets,
//! fades, gains and level matching), then stretched and/or given reverb,
//! off the audio thread. The result is cached per pad and plays as one
//! clip. Markers stay in the original file's time and are moved with the
//! tempo when the timeline is built. AutoLoop Tail analyses the original
//! render and suggests a loop marker.

use std::collections::HashMap;
use std::sync::Arc;

use sbj_backend::AudioBackend;
use sbj_engine::{AudioBuffer, Engine, EngineConfig, PlayerId, Samples};
use sbj_media::process::{MAX_SPEED, MIN_SPEED, find_tail_loop, reverb, stretch};

use crate::show::{self, ClipDoc, CueDoc, CueProblem, PadTarget};
use crate::{Result, Session, SessionError, ShowError};

/// The file name a processed pad's single clip uses.
pub(crate) const PROCESSED: &str = "\u{0}processed";

/// A pad's processed audio.
pub(crate) struct Processed {
    /// What it was made from (settings, clips, level gains, rate).
    fingerprint: String,
    buffer: Arc<AudioBuffer>,
    speed: f64,
}

/// A suggested loop, in seconds of the pad's own (unstretched) time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AutoLoop {
    pub start: f64,
    pub end: f64,
    /// 0–1; above ~0.8 is seamless.
    pub score: f32,
}

/// Renders `timeline` offline into a buffer of `channels` channels.
fn render(timeline: sbj_engine::Timeline, channels: u16) -> Option<AudioBuffer> {
    let rate = timeline.sample_rate();
    let length = timeline.length();
    let mut config = EngineConfig::new(rate, channels);
    config.players = 1;
    config.gain_ramp_frames = 0;
    config.declick_frames = 0;
    let (mut controller, mut renderer) = Engine::create(config).ok()?;
    controller.load(PlayerId(0), timeline).ok()?;
    controller.play(PlayerId(0)).ok()?;
    let ch = usize::from(channels);
    let mut out = vec![0.0f32; length as usize * ch];
    for block in out.chunks_mut(4096 * ch) {
        renderer.process(block);
    }
    AudioBuffer::from_interleaved(rate, channels, out).ok()
}

impl<B: AudioBackend> Session<B> {
    /// A cue's clips rendered as they'd play, without markers or looping.
    fn render_plain(
        &self,
        cue: &CueDoc,
        rate: u32,
        audio: &HashMap<String, Arc<AudioBuffer>>,
    ) -> Option<AudioBuffer> {
        let mut plain = cue.clone();
        plain.markers.clear();
        plain.looping = false;
        let (timeline, _) =
            show::cue_timeline(&plain, rate, audio, &|_| PadTarget::Empty, &|file| {
                self.level_gain(cue, file)
            });
        if timeline.length() == 0 {
            return None;
        }
        let channels = audio
            .values()
            .map(|b| b.channels())
            .max()
            .unwrap_or(1)
            .min(2);
        render(timeline, channels)
    }

    /// The cue and audio to build a timeline from: unchanged, or for a
    /// processed pad one clip of processed audio with its markers moved
    /// to the new tempo.
    pub(crate) fn timeline_inputs(
        &mut self,
        cue: &CueDoc,
        rate: u32,
        audio: HashMap<String, Arc<AudioBuffer>>,
    ) -> (CueDoc, HashMap<String, Arc<AudioBuffer>>) {
        if !cue.is_processed() {
            self.processed.remove(&cue.slot);
            return (cue.clone(), audio);
        }
        let levels: Vec<f32> = cue
            .clips
            .iter()
            .map(|c| self.level_gain(cue, &c.file))
            .collect();
        let fingerprint = format!(
            "{rate}|{:?}|{:?}|{:?}|{:?}|{levels:?}|{}",
            cue.clips,
            cue.tempo,
            cue.fit_seconds,
            cue.reverb,
            audio.len()
        );
        let cached = self
            .processed
            .get(&cue.slot)
            .is_some_and(|p| p.fingerprint == fingerprint);
        if !cached {
            let Some(plain) = self.render_plain(cue, rate, &audio) else {
                return (cue.clone(), audio);
            };
            let seconds = plain.frames() as f64 / f64::from(rate);
            let wanted = match cue.fit_seconds.filter(|s| *s > 0.0) {
                Some(target) => seconds / target,
                None => cue.tempo.unwrap_or(1.0),
            };
            let speed = if wanted.is_finite() {
                wanted.clamp(MIN_SPEED, MAX_SPEED)
            } else {
                1.0
            };
            if (speed - wanted).abs() > 1e-6 {
                self.problems.push(CueProblem {
                    slot: cue.slot,
                    message: format!(
                        "can't fit {seconds:.1} s into {:.1} s (that's {:.0} % speed; the limits are {:.0}–{:.0} %)",
                        cue.fit_seconds.unwrap_or(0.0),
                        wanted * 100.0,
                        MIN_SPEED * 100.0,
                        MAX_SPEED * 100.0
                    ),
                });
            }
            let mut buffer = stretch(&plain, speed);
            if let Some(r) = cue.reverb.filter(|r| r.mix > 0.0) {
                buffer = reverb(&buffer, r.mix, r.size);
            }
            self.processed.insert(
                cue.slot,
                Processed {
                    fingerprint,
                    buffer: Arc::new(buffer),
                    speed,
                },
            );
        }
        let processed = &self.processed[&cue.slot];
        let speed = processed.speed;
        let mut out = cue.clone();
        out.clips = vec![ClipDoc::file(PROCESSED)];
        for marker in &mut out.markers {
            marker.time /= speed;
            if let Some(to) = marker.action.to.as_mut()
                && let Some(t) = to.time.as_mut()
            {
                *t /= speed;
            }
        }
        let mut audio = HashMap::new();
        audio.insert(PROCESSED.to_string(), Arc::clone(&processed.buffer));
        (out, audio)
    }

    /// The speed a processed pad plays at (1 = normal), once loaded.
    pub fn cue_speed(&self, slot: u32) -> f64 {
        self.processed.get(&slot).map_or(1.0, |p| p.speed)
    }

    /// Finds a seamless loop in the last `window_seconds` of a pad (before
    /// any fade-out), for AutoLoop Tail. Times are in the pad's own
    /// (unstretched) time, ready for a loop marker. `Ok(None)` if nothing
    /// loops well.
    pub fn autoloop_tail(&mut self, slot: u32, window_seconds: f64) -> Result<Option<AutoLoop>> {
        let cue = self
            .show
            .cue(slot)
            .cloned()
            .ok_or(SessionError::InvalidCue(slot))?;
        if cue.playlist.is_some() || cue.label {
            return Err(SessionError::Show(ShowError::Invalid(
                "AutoLoop Tail works on pads with clips, not playlists".into(),
            )));
        }
        let rate = self
            .loaded
            .get(&slot)
            .and_then(|l| self.outputs.get(l.output))
            .and_then(|o| o.live.as_ref())
            .map_or(48_000, |l| l.config.sample_rate);
        let audio = self.audio_at_rate(&cue, rate);
        let Some(plain) = self.render_plain(&cue, rate, &audio) else {
            return Err(SessionError::Show(ShowError::Invalid(
                "the pad has no audio to analyse".into(),
            )));
        };
        let to_seconds = |s: Samples| s as f64 / f64::from(rate);
        Ok(find_tail_loop(&plain, window_seconds).map(|l| AutoLoop {
            start: to_seconds(l.start),
            end: to_seconds(l.end),
            score: l.score,
        }))
    }
}
