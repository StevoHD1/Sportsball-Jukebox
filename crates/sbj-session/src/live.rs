//! The Duck button, Stop All's style, and the show's other "live"
//! settings (played style, text colour, space bar, keys).
//!
//! The Duck button is one control with two behaviours: a quick tap
//! toggles it on or off; pressing and holding ducks only while held (push
//! to talk). Everything playing on every output is turned down and/or
//! muffled, including pads fired while it's on; previews in the
//! headphones aren't.

use std::time::{Duration, Instant};

use sbj_backend::AudioBackend;
use sbj_engine::seconds_to_samples;
use serde::{Deserialize, Deserializer};

use crate::preview::PREVIEW_PLAYER;
use crate::show::{DuckSettings, PlayedStyle, SpaceAction, StopAllStyle};
use crate::{Result, Session};

/// Presses shorter than this are taps (toggle); longer ones are holds.
pub const DUCK_TAP: Duration = Duration::from_millis(350);

fn present<'de, D, T>(d: D) -> std::result::Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Some(Option::deserialize(d)?))
}

/// Show-wide live settings to change: fields left out stay as they are;
/// for the clearable ones `null` clears.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct LiveSettings {
    #[serde(default)]
    pub played_style: Option<PlayedStyle>,
    #[serde(default, deserialize_with = "present")]
    pub played_image: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub text_color: Option<Option<String>>,
    #[serde(default)]
    pub duck: Option<DuckSettings>,
    #[serde(default)]
    pub stop_all_style: Option<StopAllStyle>,
    #[serde(default)]
    pub space_action: Option<SpaceAction>,
    #[serde(default, deserialize_with = "present")]
    pub stop_all_key: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub duck_key: Option<Option<String>>,
}

fn clean(s: Option<String>) -> Option<String> {
    s.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// The Duck button's state.
#[derive(Debug, Default)]
pub(crate) struct DuckState {
    pub(crate) on: bool,
    /// When the current press started, and whether it was on before.
    press: Option<(Instant, bool)>,
}

impl DuckSettings {
    /// Clamped to sensible ranges.
    fn clamped(self) -> Self {
        let finite = |x: f32| x.is_finite().then_some(x);
        Self {
            db: self.db.and_then(finite).map(|d| d.clamp(-60.0, 0.0)),
            cutoff_hz: self
                .cutoff_hz
                .and_then(finite)
                .map(|c| c.clamp(80.0, 20_000.0)),
            fade: if self.fade.is_finite() {
                self.fade.clamp(0.0, 10.0)
            } else {
                0.5
            },
        }
    }

    /// Linear gain while ducked.
    pub fn gain(&self) -> f32 {
        self.db.map_or(1.0, |d| 10f32.powf(d / 20.0))
    }
}

impl<B: AudioBackend> Session<B> {
    /// Changes show-wide live settings (see [`LiveSettings`]).
    pub fn set_live_settings(&mut self, settings: LiveSettings) -> Result<()> {
        let before = self.show.clone();
        let show = &mut self.show;
        if let Some(style) = settings.played_style {
            show.played_style = Some(style);
        }
        if let Some(image) = settings.played_image {
            show.played_image = clean(image);
        }
        if let Some(color) = settings.text_color {
            show.text_color = clean(color);
        }
        if let Some(style) = settings.stop_all_style {
            show.stop_all_style = StopAllStyle {
                volume: style.volume,
                cutoff_hz: style
                    .cutoff_hz
                    .filter(|c| c.is_finite())
                    .map(|c| c.clamp(80.0, 20_000.0)),
            };
        }
        if let Some(action) = settings.space_action {
            show.space_action = action;
        }
        if let Some(key) = settings.stop_all_key {
            show.controls.stop_all_key = clean(key);
        }
        if let Some(key) = settings.duck_key {
            show.controls.duck_key = clean(key);
        }
        let duck_changed = settings.duck.is_some_and(|d| d.clamped() != show.duck);
        if let Some(duck) = settings.duck {
            show.duck = duck.clamped();
        }
        if self.show != before {
            self.dirty = true;
        }
        if duck_changed && self.duck.on {
            self.apply_duck(true);
        }
        Ok(())
    }

    /// Whether the Duck button is on.
    pub fn duck_active(&self) -> bool {
        self.duck.on
    }

    /// Turns the duck on or off (over the duck's fade).
    pub fn set_duck(&mut self, on: bool) {
        self.duck.press = None;
        if self.duck.on != on {
            self.duck.on = on;
            self.apply_duck(true);
        }
    }

    pub fn toggle_duck(&mut self) {
        self.set_duck(!self.duck.on);
    }

    /// The Duck button went down: it ducks straight away.
    pub fn duck_press(&mut self) {
        let was_on = self.duck.on;
        self.set_duck(true);
        self.duck.press = Some((Instant::now(), was_on));
    }

    /// The Duck button came up: after a hold it comes back (push to
    /// talk); a tap leaves it on, or turns it off if it was already on.
    pub fn duck_release(&mut self) {
        if let Some((pressed, _)) = self.duck.press {
            self.duck_release_after(pressed.elapsed());
        }
    }

    /// [`Session::duck_release`] after a press of `held`.
    pub fn duck_release_after(&mut self, held: Duration) {
        let Some((_, was_on)) = self.duck.press.take() else {
            return;
        };
        if was_on || held >= DUCK_TAP {
            self.set_duck(false);
        }
    }

    /// Sends the duck to every output (`fade` = over the duck's fade,
    /// else at once).
    pub(crate) fn apply_duck(&mut self, fade: bool) {
        for index in 0..self.outputs.len() {
            self.apply_duck_to(index, fade);
        }
    }

    pub(crate) fn apply_duck_to(&mut self, index: usize, fade: bool) {
        let settings = self.show.duck;
        let on = self.duck.on;
        let Some(live) = self.outputs.get_mut(index).and_then(|o| o.live.as_mut()) else {
            return;
        };
        let frames = if fade {
            u32::try_from(seconds_to_samples(settings.fade, live.config.sample_rate))
                .unwrap_or(u32::MAX)
        } else {
            0
        };
        let _ = live.controller.set_duckable(PREVIEW_PLAYER, false);
        let _ = if on {
            live.controller
                .set_duck(settings.gain(), settings.cutoff_hz, frames)
        } else {
            live.controller.set_duck(1.0, None, frames)
        };
    }
}
