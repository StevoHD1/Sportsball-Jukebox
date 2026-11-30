//! The app model: a show (pads, timelines, markers, outputs) playing
//! through one or more audio devices.
//!
//! * Each logical output in the show gets its own engine and device
//!   stream, so interfaces run independently on their own clocks.
//! * Each pad slot maps to the engine player with the same index, on
//!   whichever output the cue is routed to.
//! * If an output's device fails, [`Session::poll`] reopens it on the
//!   backup device (or the system default) and resumes what was playing.
//!
//! This is what the UI drives (through `sbj-ffi`). Slow work (decoding
//! files) can be done without holding the session, via [`decode_files`]
//! and [`Session::add_sound`].

pub mod show;

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use sbj_backend::{
    AudioBackend, BackendError, DeviceInfo, OutputStream, StreamConfig, StreamHealth,
};
use sbj_engine::{
    AudioBuffer, Controller, Engine, EngineConfig, EngineError, Event, PlayerId,
    samples_to_seconds, seconds_to_samples,
};
use sbj_media::MediaError;

mod actions;
mod collect;
pub mod control;
mod diagnostics;
mod library;
pub mod log;
mod playback;
mod played;
mod playlist;
mod preview;
mod remote;
mod rundown;
mod transport;
pub use diagnostics::EventEntry;
mod bulk;
mod live;
mod process;
mod undo;
mod watch;
pub use bulk::PadChanges;
pub use collect::CollectPlan;
pub use library::LibraryEntry;
pub use live::{DUCK_TAP, LiveSettings};
pub use process::AutoLoop;
pub use remote::RemoteError;
pub use watch::{AUDIO_EXTENSIONS, WATCH_DEFAULT_TYPES, WatchFolder, is_online_only};

pub use log::{LogEntry, LogTotal};

pub use preview::{FILE_PREVIEW, PreviewState};
mod preflight;

pub use control::{ControlMessage, LearnTarget, MidiMessage};
pub use preflight::{Check, CheckLevel, Preflight};
pub use show::{
    ActionDoc, ActionKind, BankDefaults, ClipDoc, ControlsDoc, CueDoc, CueProblem, CurveDoc,
    DEFAULT_FADE_OUT, DeviceRef, DuckSettings, EqDoc, FireAction, FireActionKind,
    MAX_PADS_PER_BANK, MAX_SLOTS, MarkerDoc, MidiKind, MidiTrigger, OutputDoc, PadDefaults,
    PadTarget, PlayMode, PlayedStyle, PlaylistDoc, Retrigger, ReverbDoc, RouteDoc, RundownItem,
    Show, ShowColor, ShowError, SpaceAction, StopAllStyle, TargetDoc,
};

/// How often to retry an output whose devices are all unavailable.
pub const DEFAULT_RETRY_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Debug)]
pub enum SessionError {
    InvalidCue(u32),
    InvalidOutput(u32),
    NoOutput,
    Backend(BackendError),
    Engine(EngineError),
    Media(MediaError),
    Show(ShowError),
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidCue(i) => write!(f, "pad {} does not exist", i + 1),
            Self::InvalidOutput(i) => write!(f, "output {} does not exist", i + 1),
            Self::NoOutput => write!(f, "the cue's audio output is not available"),
            Self::Backend(e) => e.fmt(f),
            Self::Engine(e) => e.fmt(f),
            Self::Media(e) => e.fmt(f),
            Self::Show(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for SessionError {}

impl From<BackendError> for SessionError {
    fn from(e: BackendError) -> Self {
        Self::Backend(e)
    }
}
impl From<EngineError> for SessionError {
    fn from(e: EngineError) -> Self {
        Self::Engine(e)
    }
}
impl From<MediaError> for SessionError {
    fn from(e: MediaError) -> Self {
        Self::Media(e)
    }
}
impl From<ShowError> for SessionError {
    fn from(e: ShowError) -> Self {
        Self::Show(e)
    }
}

pub type Result<T> = std::result::Result<T, SessionError>;

// ---------------------------------------------------------------------
// Sounds
// ---------------------------------------------------------------------

/// A decoded audio file, with copies converted to output sample rates.
#[derive(Debug, Clone)]
pub struct Sound {
    original: Arc<AudioBuffer>,
    by_rate: HashMap<u32, Arc<AudioBuffer>>,
    analysis: sbj_media::Analysis,
}

impl Sound {
    /// Decodes `path` and pre-converts it to each of `rates`. Slow: call
    /// off the main thread.
    pub fn load(path: impl AsRef<Path>, rates: &[u32]) -> Result<Self> {
        Self::from_buffer(sbj_media::decode_file(path)?, rates)
    }

    pub fn from_buffer(buffer: AudioBuffer, rates: &[u32]) -> Result<Self> {
        let analysis = sbj_media::analyze(&buffer);
        let mut sound = Self {
            original: Arc::new(buffer),
            by_rate: HashMap::new(),
            analysis,
        };
        for &rate in rates {
            sound.at_rate(rate)?;
        }
        Ok(sound)
    }

    pub fn duration_seconds(&self) -> f64 {
        samples_to_seconds(self.original.frames(), self.original.sample_rate())
    }

    pub fn channels(&self) -> u16 {
        self.original.channels()
    }

    /// Memory used by this sound's decoded audio, in bytes.
    pub fn memory_bytes(&self) -> u64 {
        let samples: usize = std::iter::once(&self.original)
            .chain(self.by_rate.values())
            .map(|b| b.data().len())
            .sum();
        (samples * std::mem::size_of::<f32>()) as u64
    }

    pub fn original(&self) -> &Arc<AudioBuffer> {
        &self.original
    }

    /// Loudness, peak and silence, measured when the sound was decoded.
    pub fn analysis(&self) -> &sbj_media::Analysis {
        &self.analysis
    }

    /// The audio at `rate`, converting (slow) the first time.
    fn at_rate(&mut self, rate: u32) -> Result<Arc<AudioBuffer>> {
        if self.original.sample_rate() == rate {
            return Ok(Arc::clone(&self.original));
        }
        if let Some(b) = self.by_rate.get(&rate) {
            return Ok(Arc::clone(b));
        }
        let converted = Arc::new(sbj_media::resample(&self.original, rate)?);
        self.by_rate.insert(rate, Arc::clone(&converted));
        Ok(converted)
    }
}

/// Result of decoding a batch of files.
#[derive(Debug, Default)]
pub struct DecodeReport {
    /// Keyed by the file string as written in the show.
    pub sounds: Vec<(String, Sound)>,
    /// File and reason.
    pub failures: Vec<(String, String)>,
}

/// Decodes files in parallel, without touching any session. `show_dir`
/// lets moved shows find their audio (see [`show::resolve_file`]).
pub fn decode_files(files: &[String], show_dir: Option<&Path>, rates: &[u32]) -> DecodeReport {
    let workers = std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .clamp(1, 8);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results = std::sync::Mutex::new(DecodeReport::default());

    std::thread::scope(|scope| {
        for _ in 0..workers.min(files.len()) {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(file) = files.get(i) else { break };
                    let outcome = match show::resolve_file(file, show_dir) {
                        None => Err("file not found".to_string()),
                        Some(path) => Sound::load(&path, rates).map_err(|e| e.to_string()),
                    };
                    let mut report = results.lock().unwrap_or_else(|e| e.into_inner());
                    match outcome {
                        Ok(sound) => report.sounds.push((file.clone(), sound)),
                        Err(why) => report.failures.push((file.clone(), why)),
                    }
                }
            });
        }
    });
    results.into_inner().unwrap_or_else(|e| e.into_inner())
}

/// Min/max peaks of `buffer` (all channels mixed) in `buckets` equal
/// slices, for drawing waveforms.
pub fn waveform(buffer: &AudioBuffer, buckets: usize) -> Vec<(f32, f32)> {
    let frames = buffer.frames() as usize;
    let ch = usize::from(buffer.channels());
    if buckets == 0 || frames == 0 {
        return Vec::new();
    }
    let data = buffer.data();
    (0..buckets)
        .map(|b| {
            let from = b * frames / buckets;
            let to = ((b + 1) * frames / buckets).max(from + 1).min(frames);
            let mut lo = 0.0f32;
            let mut hi = 0.0f32;
            for frame in data[from * ch..to * ch].chunks_exact(ch) {
                for &s in frame {
                    lo = lo.min(s);
                    hi = hi.max(s);
                }
            }
            (lo, hi)
        })
        .collect()
}

// ---------------------------------------------------------------------
// State snapshots for the UI
// ---------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct CueState {
    pub assigned: bool,
    pub playing: bool,
    pub looping: bool,
    /// The cue's output is open and the cue is loaded on it.
    pub ready: bool,
    /// Playing a vamp: pressing the pad will let it continue.
    pub holding: bool,
    /// Playlist pads: index (in the playlist's items) of the song playing
    /// or last played.
    pub item: Option<u32>,
    /// Playlist pads: the item the next press or auto-advance will play.
    pub next_item: Option<u32>,
    pub position_seconds: f64,
    pub duration_seconds: f64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutputStatus {
    /// Playing through its preferred device (or the system default).
    Running,
    /// Playing through its backup because the preferred device is missing
    /// or failed.
    OnBackup,
    /// No device available; retrying.
    Offline,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OutputState {
    pub name: String,
    pub status: OutputStatus,
    pub device_id: Option<String>,
    pub device_name: Option<String>,
    pub sample_rate: u32,
    pub channels: u16,
    /// Device-reported glitches since this device was opened.
    pub xruns: u64,
    pub error: Option<String>,
}

// ---------------------------------------------------------------------
// Session
// ---------------------------------------------------------------------

struct Live<S> {
    device: DeviceInfo,
    config: StreamConfig,
    controller: Controller,
    stream: S,
}

struct OutputRuntime<S> {
    live: Option<Live<S>>,
    on_backup: bool,
    error: Option<String>,
    retry_at: Option<Instant>,
    /// Glitches already logged.
    seen_xruns: u64,
    /// Glitches before the count was last reset.
    glitch_offset: u64,
}

impl<S> Default for OutputRuntime<S> {
    fn default() -> Self {
        Self {
            live: None,
            on_backup: false,
            error: None,
            retry_at: None,
            seen_xruns: 0,
            glitch_offset: 0,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct LoadedCue {
    output: usize,
    length_seconds: f64,
}

pub struct Session<B: AudioBackend> {
    backend: B,
    show: Show,
    show_path: Option<PathBuf>,
    dirty: bool,
    library: HashMap<String, Sound>,
    file_errors: HashMap<String, String>,
    outputs: Vec<OutputRuntime<B::Stream>>,
    loaded: HashMap<u32, LoadedCue>,
    problems: Vec<CueProblem>,
    notices: Vec<String>,
    master_gain: f32,
    retry_interval: Duration,
    /// Watch folder scanning (see `watch`).
    watch: watch::WatchState,
    /// The Duck button.
    duck: live::DuckState,
    /// The pad (and its players) Pause Last paused.
    paused_last: Option<(u32, Vec<PlayerId>)>,
    /// Processed audio for pads with tempo, Fit To Time or reverb.
    processed: HashMap<u32, process::Processed>,
    downloads: watch::Downloads,
    watch_interval: Duration,
    /// Override for the engine's declick length (tests use 0).
    declick_seconds: Option<f64>,
    current_bank: u32,
    /// Rundown step GO fires next.
    standby: Option<usize>,
    learning: Option<LearnTarget>,
    last_control: Option<String>,
    /// Duck factor (linear) currently applied to each slot.
    duck_applied: HashMap<u32, f32>,
    /// When each slot was last fired, so a cue counts as playing before
    /// the audio thread has started it.
    recent_fires: HashMap<u32, Instant>,
    /// Pads in the order they last started (for Fade Last / Stop Last).
    fire_order: Vec<u32>,
    history: undo::UndoHistory,
    /// "Duck others for X seconds" actions in effect.
    timed_ducks: Vec<actions::TimedDuck>,
    /// "Fire pad after X seconds" actions waiting.
    scheduled_fires: Vec<(Instant, u32)>,
    /// How deep pad actions are nested (A fires B fires C), to stop loops.
    action_depth: u8,
    /// Pads marked as played this game (not saved with the show).
    played: std::collections::BTreeSet<u32>,
    /// Recent events (see `diagnostics`).
    events: std::collections::VecDeque<EventEntry>,
    playlists: HashMap<u32, playlist::PlaylistState>,
    /// The pad being previewed, and on which output.
    previewing: Option<(u32, usize)>,
    /// The library file being previewed (with `previewing` slot
    /// `preview::FILE_PREVIEW`).
    previewing_file: Option<String>,
    /// Length of what is being previewed, seconds.
    preview_length: f64,
    /// The preview was paused (play resumes it).
    preview_paused: bool,
    log: log::PlayLog,
}

impl<B: AudioBackend> Session<B> {
    /// A session with an empty default show. No device is opened until
    /// [`Session::open_outputs`].
    pub fn new(backend: B) -> Self {
        Self {
            backend,
            show: Show::default(),
            show_path: None,
            dirty: false,
            library: HashMap::new(),
            file_errors: HashMap::new(),
            outputs: vec![OutputRuntime::default()],
            loaded: HashMap::new(),
            problems: Vec::new(),
            notices: Vec::new(),
            master_gain: 1.0,
            retry_interval: DEFAULT_RETRY_INTERVAL,
            watch: watch::WatchState::default(),
            duck: live::DuckState::default(),
            paused_last: None,
            processed: HashMap::new(),
            downloads: watch::Downloads::default(),
            watch_interval: watch::DEFAULT_WATCH_INTERVAL,
            declick_seconds: None,
            current_bank: 0,
            standby: None,
            learning: None,
            last_control: None,
            duck_applied: HashMap::new(),
            recent_fires: HashMap::new(),
            fire_order: Vec::new(),
            history: undo::UndoHistory::default(),
            timed_ducks: Vec::new(),
            scheduled_fires: Vec::new(),
            action_depth: 0,
            played: std::collections::BTreeSet::new(),
            events: std::collections::VecDeque::new(),
            playlists: HashMap::new(),
            previewing: None,
            previewing_file: None,
            preview_length: 0.0,
            preview_paused: false,
            log: log::PlayLog::new(),
        }
    }

    /// Overrides the length of the click-removing crossfades and stop
    /// fades (0 = hard cuts). Takes effect when outputs are next opened.
    pub fn set_declick(&mut self, seconds: f64) {
        self.declick_seconds = Some(seconds.max(0.0));
    }

    /// How often to retry an output whose devices are all unavailable.
    pub fn set_retry_interval(&mut self, interval: Duration) {
        self.retry_interval = interval;
    }

    pub fn backend(&self) -> &B {
        &self.backend
    }

    pub fn devices(&self) -> Result<Vec<DeviceInfo>> {
        Ok(self.backend.output_devices()?)
    }

    // ---- Show document ------------------------------------------------

    pub fn show(&self) -> &Show {
        &self.show
    }

    pub fn show_path(&self) -> Option<&Path> {
        self.show_path.as_deref()
    }

    /// Unsaved changes since the last load or save.
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Replaces the show. Everything stops. `sounds` should hold the
    /// decoded audio for the show's files (see [`decode_files`]); any
    /// missing files are reported as cue problems.
    pub fn install_show(&mut self, show: Show, path: Option<PathBuf>, decoded: DecodeReport) {
        self.close_outputs();
        self.library.clear();
        self.file_errors.clear();
        self.add_decoded(decoded);
        self.show = show;
        self.show_path = path;
        self.current_bank = 0;
        self.standby = self.pad_step_from(0);
        self.learning = None;
        self.dirty = false;
        self.played.clear();
        self.duck = live::DuckState::default();
        self.paused_last = None;
        self.processed.clear();
        self.reset_watch();
        self.reset_undo();
        self.outputs = (0..self.show.outputs.len())
            .map(|_| OutputRuntime::default())
            .collect();
        if let Some(path) = &self.show_path {
            let message = format!("Opened \"{}\" ({}).", self.show.name, path.display());
            self.log_event("info", "show", message);
        }
        if !self.file_errors.is_empty() {
            let mut files: Vec<String> = self.file_errors.keys().cloned().collect();
            files.sort();
            let message = format!(
                "{} audio file{} couldn't be loaded: {}",
                files.len(),
                if files.len() == 1 { "" } else { "s" },
                files.join(", ")
            );
            self.log_event("error", "show", message);
        }
        self.open_outputs();
    }

    pub fn new_show(&mut self) {
        self.install_show(Show::default(), None, DecodeReport::default());
    }

    pub fn save_show(&mut self, path: &Path) -> Result<()> {
        if let Err(e) = self.show.save(path) {
            self.log_event(
                "error",
                "show",
                format!("Couldn't save {}: {e}", path.display()),
            );
            return Err(e.into());
        }
        self.show_path = Some(path.to_path_buf());
        self.dirty = false;
        Ok(())
    }

    fn show_dir(&self) -> Option<PathBuf> {
        self.show_path
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
    }

    /// Renames the show and sets the grid: pads per bank, columns and bank
    /// names. Cues keep their position within their bank; shrinking is
    /// refused while cues occupy pads or banks that would be removed.
    pub fn set_show_settings(
        &mut self,
        name: &str,
        slots: u32,
        columns: u32,
        banks: Vec<String>,
    ) -> Result<()> {
        let invalid = |m: String| Err(SessionError::Show(ShowError::Invalid(m)));
        if slots == 0 || slots > MAX_PADS_PER_BANK {
            return invalid(format!("pads per bank must be 1-{MAX_PADS_PER_BANK}"));
        }
        if banks.is_empty() || slots * banks.len() as u32 > MAX_SLOTS {
            return invalid(format!(
                "at least one bank, and at most {MAX_SLOTS} pads in total"
            ));
        }
        let old_slots = self.show.slots;
        for cue in &self.show.cues {
            let (bank, pad) = (cue.slot / old_slots, cue.slot % old_slots);
            if pad >= slots || bank as usize >= banks.len() {
                return invalid(format!(
                    "\"{}\" (bank {}, pad {}) is in a pad that would be removed",
                    cue.title,
                    bank + 1,
                    pad + 1
                ));
            }
        }
        // Renumber cues if the bank size changed, keeping bank and pad.
        let mut moved = Vec::new();
        if slots != old_slots {
            let renumber = |slot: u32| (slot / old_slots) * slots + slot % old_slots;
            for cue in &mut self.show.cues {
                moved.push(cue.slot);
                cue.slot = renumber(cue.slot);
                moved.push(cue.slot);
            }
            self.remap_pads(renumber);
        }
        self.show.name = name.to_string();
        self.show.slots = slots;
        self.show.columns = columns.clamp(1, 16);
        self.show.banks = banks;
        let bank_count = self.show.banks.len() as u32;
        self.show.single_play.retain(|&b| b < bank_count);
        self.show.bank_defaults.retain(|d| d.bank < bank_count);
        self.current_bank = self.current_bank.min(self.show.banks.len() as u32 - 1);
        self.dirty = true;
        moved.sort_unstable();
        moved.dedup();
        for slot in moved {
            self.load_cue(slot);
        }
        Ok(())
    }

    /// Sets how long Stop All takes to fade everything out.
    pub fn set_stop_all_fade(&mut self, seconds: f64) {
        let seconds = if seconds.is_finite() {
            seconds.clamp(0.0, 30.0)
        } else {
            0.5
        };
        if self.show.stop_all_fade != seconds {
            self.show.stop_all_fade = seconds;
            self.dirty = true;
        }
    }

    // ---- Banks ------------------------------------------------------------

    pub fn current_bank(&self) -> u32 {
        self.current_bank
    }

    pub fn set_bank(&mut self, bank: u32) -> Result<()> {
        if bank as usize >= self.show.banks.len() {
            return Err(SessionError::Show(ShowError::Invalid(format!(
                "bank {} does not exist",
                bank + 1
            ))));
        }
        self.current_bank = bank;
        Ok(())
    }

    /// Moves to the next (or previous) bank, wrapping around.
    pub fn step_bank(&mut self, forward: bool) {
        let count = self.show.banks.len() as u32;
        self.current_bank = if forward {
            (self.current_bank + 1) % count
        } else {
            (self.current_bank + count - 1) % count
        };
    }

    // ---- Sounds -------------------------------------------------------

    /// Sample rates of the open outputs; decode with these to keep
    /// resampling off the session.
    pub fn output_rates(&self) -> Vec<u32> {
        let mut rates: Vec<u32> = self
            .outputs
            .iter()
            .filter_map(|o| o.live.as_ref().map(|l| l.config.sample_rate))
            .collect();
        rates.sort_unstable();
        rates.dedup();
        rates
    }

    pub fn add_sound(&mut self, file: String, sound: Sound) {
        self.file_errors.remove(&file);
        self.library.insert(file, sound);
    }

    fn add_decoded(&mut self, decoded: DecodeReport) {
        for (file, sound) in decoded.sounds {
            self.add_sound(file, sound);
        }
        for (file, why) in decoded.failures {
            self.file_errors.insert(file, why);
        }
    }

    pub fn has_sound(&self, file: &str) -> bool {
        self.library.contains_key(file)
    }

    /// The decoded audio for `file`, at its original rate.
    pub fn sound_buffer(&self, file: &str) -> Option<Arc<AudioBuffer>> {
        self.library.get(file).map(|s| Arc::clone(s.original()))
    }

    /// A decoded sound, if loaded.
    pub fn sound(&self, file: &str) -> Option<&Sound> {
        self.library.get(file)
    }

    // ---- Outputs ------------------------------------------------------

    /// Opens every output's device and loads its cues.
    pub fn open_outputs(&mut self) {
        for index in 0..self.outputs.len() {
            self.open_output(index);
        }
    }

    pub fn close_outputs(&mut self) {
        for output in &mut self.outputs {
            *output = OutputRuntime::default();
        }
        self.loaded.clear();
    }

    /// Replaces the output list. Outputs whose settings changed are
    /// reopened; cues routed to removed outputs move to the first.
    pub fn set_outputs(&mut self, outputs: Vec<OutputDoc>) -> Result<()> {
        if outputs.is_empty() {
            return Err(SessionError::Show(ShowError::Invalid(
                "a show needs at least one output".into(),
            )));
        }
        let all: Vec<u32> = self.show.cues.iter().map(|c| c.slot).collect();
        let before = self.reach(&all);
        let old = std::mem::replace(&mut self.show.outputs, outputs);
        let count = self.show.outputs.len();
        if self
            .show
            .preview_output
            .is_some_and(|p| p as usize >= count)
        {
            self.show.preview_output = None;
            self.previewing = None;
        }
        if self
            .show
            .library_output
            .is_some_and(|p| p as usize >= count)
        {
            self.show.library_output = None;
            self.previewing = None;
        }
        for cue in &mut self.show.cues {
            if cue.output as usize >= count {
                cue.output = 0;
            }
        }
        self.outputs.truncate(count);
        self.outputs.resize_with(count, OutputRuntime::default);
        self.loaded.retain(|_, l| l.output < count);
        for index in 0..count {
            let changed = old.get(index) != Some(&self.show.outputs[index]);
            if changed || self.outputs[index].live.is_none() {
                self.open_output(index);
            }
        }
        // Cues moved off removed outputs need loading on their new one.
        let slots: Vec<u32> = self.show.cues.iter().map(|c| c.slot).collect();
        for slot in slots {
            if !self.loaded.contains_key(&slot) {
                self.load_cue(slot);
            }
        }
        // Markers on pads that now share (or no longer share) an output
        // with the pad they act on.
        self.reload_if_reach_changed(&all, &before, &[]);
        self.dirty = true;
        Ok(())
    }

    /// Devices to try for an output, in order, with whether each counts
    /// as the backup.
    fn candidates(&self, doc: &OutputDoc) -> Vec<(DeviceInfo, bool)> {
        let devices = self.backend.output_devices().unwrap_or_default();
        let find = |r: &DeviceRef| {
            devices
                .iter()
                .find(|d| d.id.0 == r.id)
                .or_else(|| {
                    devices
                        .iter()
                        .find(|d| !r.name.is_empty() && d.name == r.name)
                })
                .cloned()
        };
        let default = devices.iter().find(|d| d.is_default).cloned();
        let mut list = Vec::new();
        match &doc.device {
            Some(r) => {
                if let Some(d) = find(r) {
                    list.push((d, false));
                }
            }
            None => {
                if let Some(d) = default.clone() {
                    list.push((d, false));
                }
            }
        }
        if let Some(d) = doc.backup.as_ref().and_then(find) {
            list.push((d, true));
        }
        if doc.device.is_some()
            && let Some(d) = default
        {
            list.push((d, true));
        }
        let mut seen = std::collections::HashSet::new();
        list.retain(|(d, _)| seen.insert(d.id.clone()));
        list
    }

    fn start_stream(&self, device: &DeviceInfo) -> Result<Live<B::Stream>> {
        let config = self.backend.preferred_config(&device.id)?;
        let mut engine = EngineConfig::new(config.sample_rate, config.channels);
        if let Some(seconds) = self.declick_seconds {
            engine.declick_frames = seconds_to_samples(seconds, config.sample_rate) as u32;
        }
        // Two players per pad: playlists crossfade between them.
        // plus one for previewing.
        engine.players = MAX_SLOTS * 2 + 1;
        let (mut controller, mut renderer) = Engine::create(engine)?;
        controller.set_master_gain(self.master_gain)?;
        let stream = self.backend.open_output(
            &device.id,
            config,
            Box::new(move |out| renderer.process(out)),
        )?;
        Ok(Live {
            device: device.clone(),
            config,
            controller,
            stream,
        })
    }

    /// (Re)opens one output on the best available device and loads its
    /// cues. Returns whether a device was opened.
    fn open_output(&mut self, index: usize) -> bool {
        if self.previewing.is_some_and(|(_, o)| o == index) {
            self.previewing = None;
        }
        let previous_error = self.outputs[index].error.take();
        self.outputs[index] = OutputRuntime::default();
        self.loaded.retain(|_, l| l.output != index);

        let doc = self.show.outputs[index].clone();
        let mut last_error = None;
        for (device, is_backup) in self.candidates(&doc) {
            match self.start_stream(&device) {
                Ok(live) => {
                    let config = live.config;
                    let output = &mut self.outputs[index];
                    output.live = Some(live);
                    output.on_backup = is_backup;
                    // Previews aren't ducked; a duck that's on applies.
                    self.apply_duck_to(index, false);
                    self.log_event(
                        "info",
                        "device",
                        format!(
                            "Output \"{}\" is playing through \"{}\" ({:.1} kHz, {} channels).",
                            doc.name,
                            device.name,
                            f64::from(config.sample_rate) / 1000.0,
                            config.channels
                        ),
                    );
                    if is_backup {
                        self.notify(format!(
                            "Output \"{}\" is using backup device \"{}\".",
                            doc.name, device.name
                        ));
                    }
                    let slots: Vec<u32> = self
                        .show
                        .cues
                        .iter()
                        .filter(|c| self.output_index(c) == index)
                        .map(|c| c.slot)
                        .collect();
                    for slot in slots {
                        self.load_cue(slot);
                    }
                    return true;
                }
                Err(e) => last_error = Some(format!("{}: {e}", device.name)),
            }
        }
        let error = last_error.unwrap_or_else(|| "no audio device available".into());
        // Retries happen every couple of seconds: log only changes.
        if previous_error.as_deref() != Some(error.as_str()) {
            self.log_event(
                "error",
                "device",
                format!("Output \"{}\" has no device: {error}", doc.name),
            );
        }
        let output = &mut self.outputs[index];
        output.error = Some(error);
        output.retry_at = Some(Instant::now() + self.retry_interval);
        false
    }

    fn output_index(&self, cue: &CueDoc) -> usize {
        (cue.output as usize).min(self.outputs.len() - 1)
    }

    pub fn outputs_state(&self) -> Vec<OutputState> {
        self.show
            .outputs
            .iter()
            .zip(&self.outputs)
            .map(|(doc, rt)| match &rt.live {
                Some(live) => OutputState {
                    name: doc.name.clone(),
                    status: if rt.on_backup {
                        OutputStatus::OnBackup
                    } else {
                        OutputStatus::Running
                    },
                    device_id: Some(live.device.id.0.clone()),
                    device_name: Some(live.device.name.clone()),
                    sample_rate: live.config.sample_rate,
                    channels: live.config.channels,
                    xruns: live
                        .stream
                        .status()
                        .xruns()
                        .saturating_sub(rt.glitch_offset),
                    error: None,
                },
                None => OutputState {
                    name: doc.name.clone(),
                    status: OutputStatus::Offline,
                    device_id: None,
                    device_name: None,
                    sample_rate: 0,
                    channels: 0,
                    xruns: 0,
                    error: rt.error.clone(),
                },
            })
            .collect()
    }

    /// The live stream of output `index`, e.g. to pull audio from an
    /// offline backend in tests.
    pub fn output_stream_mut(&mut self, index: usize) -> Option<&mut B::Stream> {
        self.outputs
            .get_mut(index)
            .and_then(|o| o.live.as_mut())
            .map(|l| &mut l.stream)
    }

    // ---- Cues ---------------------------------------------------------

    /// Builds and loads a cue onto its output, replacing what the slot
    /// held. Problems (missing files etc.) are recorded, not returned.
    fn load_cue(&mut self, slot: u32) {
        self.problems.retain(|p| p.slot != slot);
        if let Some(previous) = self.loaded.remove(&slot)
            && let Some(live) = self.outputs[previous.output].live.as_mut()
        {
            let _ = live.controller.unload(PlayerId(slot));
            let _ = live.controller.unload(playlist::player_b(slot));
        }
        self.playlists.remove(&slot);
        let Some(cue) = self.show.cue(slot).cloned() else {
            self.processed.remove(&slot);
            return;
        };
        if cue.label {
            return; // a heading: nothing to load
        }
        let index = self.output_index(&cue);
        if cue.output as usize != index {
            self.problems.push(CueProblem {
                slot,
                message: format!("output {} does not exist; using the first", cue.output + 1),
            });
        }
        if cue.playlist.is_some() {
            if self.outputs[index].live.is_some() {
                self.loaded.insert(
                    slot,
                    LoadedCue {
                        output: index,
                        length_seconds: 0.0,
                    },
                );
            }
            self.load_playlist(slot, &cue);
            return;
        }
        let Some(rate) = self.outputs[index]
            .live
            .as_ref()
            .map(|l| l.config.sample_rate)
        else {
            return;
        };
        let audio = self.audio_at_rate(&cue, rate);
        let (built, audio) = self.timeline_inputs(&cue, rate, audio);
        let (timeline, problems) = show::cue_timeline(
            &built,
            rate,
            &audio,
            &|pad| self.pad_target(&cue, pad),
            &|file| {
                if file == process::PROCESSED {
                    1.0
                } else {
                    self.level_gain(&cue, file)
                }
            },
        );
        for mut problem in problems {
            // Say why a file is missing when we know.
            if let Some(file) = problem.message.strip_prefix(show::MISSING_FILE)
                && let Some(why) = self.file_errors.get(file)
            {
                problem.message = format!("{file}: {why}");
            }
            self.problems.push(problem);
        }
        let length_seconds = samples_to_seconds(timeline.length(), rate);
        let player = PlayerId(slot);
        let Some(live) = self.outputs[index].live.as_mut() else {
            return;
        };
        let channels = live.config.channels;
        let (first, count) = match cue.route {
            None => (0, 0),
            Some(r) if r.first >= 1 && r.count >= 1 && r.first - 1 + r.count <= channels => {
                (r.first - 1, r.count)
            }
            Some(r) => {
                self.problems.push(CueProblem {
                    slot,
                    message: format!(
                        "channels {}-{} are not available on this device ({channels} channels); playing on all channels",
                        r.first,
                        r.first + r.count.saturating_sub(1)
                    ),
                });
                (0, 0)
            }
        };
        let duck = self.duck_applied.get(&slot).copied().unwrap_or(1.0);
        let loaded = live
            .controller
            .load(player, timeline)
            .and_then(|()| live.controller.set_route(player, first, count))
            .and_then(|()| live.controller.set_player_gain(player, cue.gain * duck))
            .and_then(|()| {
                live.controller
                    .set_player_eq(player, cue.eq.and_then(|e| e.engine()))
            });
        match loaded {
            Ok(()) => {
                self.loaded.insert(
                    slot,
                    LoadedCue {
                        output: index,
                        length_seconds,
                    },
                );
            }
            Err(e) => self.problems.push(CueProblem {
                slot,
                message: e.to_string(),
            }),
        }
    }

    /// The cue's clip audio converted to `rate`; failures become problems.
    pub(crate) fn audio_at_rate(
        &mut self,
        cue: &CueDoc,
        rate: u32,
    ) -> HashMap<String, Arc<AudioBuffer>> {
        let mut audio = HashMap::new();
        for clip in &cue.clips {
            if let Some(sound) = self.library.get_mut(&clip.file) {
                match sound.at_rate(rate) {
                    Ok(buffer) => {
                        audio.insert(clip.file.clone(), buffer);
                    }
                    Err(e) => self.problems.push(CueProblem {
                        slot: cue.slot,
                        message: e.to_string(),
                    }),
                }
            }
        }
        audio
    }

    /// Adds or replaces the cue in `cue.slot` and loads it. Any audio it
    /// uses that is not yet decoded is decoded now (slow); to avoid that,
    /// decode first with [`decode_files`] and [`Session::add_sound`].
    pub fn set_cue(&mut self, cue: CueDoc) -> Result<()> {
        if cue.slot >= self.show.total_slots() {
            return Err(SessionError::InvalidCue(cue.slot));
        }
        if cue.output as usize >= self.show.outputs.len() {
            return Err(SessionError::InvalidOutput(cue.output));
        }
        let missing: Vec<String> = cue
            .clips
            .iter()
            .map(|c| c.file.clone())
            .filter(|f| !self.library.contains_key(f))
            .collect();
        if !missing.is_empty() {
            let dir = self.show_dir();
            let rates = self.output_rates();
            self.add_decoded(decode_files(&missing, dir.as_deref(), &rates));
        }
        let slot = cue.slot;
        let before = self.reach(&[slot]);
        match self.show.cues.iter_mut().find(|c| c.slot == slot) {
            Some(existing) => *existing = cue,
            None => {
                self.show.cues.push(cue);
                self.show.cues.sort_by_key(|c| c.slot);
            }
        }
        self.dirty = true;
        self.load_cue(slot);
        self.reload_if_reach_changed(&[slot], &before, &[slot]);
        Ok(())
    }

    pub fn remove_cue(&mut self, slot: u32) -> Result<()> {
        if slot >= self.show.total_slots() {
            return Err(SessionError::InvalidCue(slot));
        }
        let before = self.reach(&[slot]);
        self.played.remove(&slot);
        self.show.cues.retain(|c| c.slot != slot);
        self.dirty = true;
        self.load_cue(slot);
        self.reload_if_reach_changed(&[slot], &before, &[slot]);
        Ok(())
    }

    /// Moves a cue to another pad, swapping with whatever is there.
    pub fn move_cue(&mut self, from: u32, to: u32) -> Result<()> {
        for s in [from, to] {
            if s >= self.show.total_slots() {
                return Err(SessionError::InvalidCue(s));
            }
        }
        let swap = |slot: u32| match slot {
            s if s == from => to,
            s if s == to => from,
            s => s,
        };
        for cue in &mut self.show.cues {
            cue.slot = swap(cue.slot);
        }
        // Markers keep acting on the same sound, wherever it moved.
        let referrers = self.remap_pads(swap);
        self.show.cues.sort_by_key(|c| c.slot);
        self.dirty = true;
        self.load_cue(from);
        self.load_cue(to);
        for slot in referrers {
            if slot != from && slot != to {
                self.load_cue(slot);
            }
        }
        Ok(())
    }

    /// Rewrites the pads that Fire/StopPad markers act on; returns the
    /// slots of the cues whose markers changed.
    fn remap_pads(&mut self, map: impl Fn(u32) -> u32) -> Vec<u32> {
        self.played = self.played.iter().map(|&slot| map(slot)).collect();
        for item in &mut self.show.rundown {
            item.pad = item.pad.map(&map);
        }
        for cue in &mut self.show.cues {
            for action in &mut cue.on_fire {
                if action.target_pad().is_some() {
                    action.pad = action.pad.map(&map);
                }
            }
        }
        let mut changed = Vec::new();
        for cue in &mut self.show.cues {
            let mut touched = false;
            for marker in &mut cue.markers {
                if let Some(pad) = marker.action.target_pad() {
                    let new = map(pad);
                    if new != pad {
                        marker.action.pad = Some(new);
                        touched = true;
                    }
                }
            }
            if touched {
                changed.push(cue.slot);
            }
        }
        changed
    }

    /// Gain that level matching applies to `file` on `cue` (1.0 when off,
    /// opted out, or the file is unknown).
    pub fn level_gain(&self, cue: &CueDoc, file: &str) -> f32 {
        let Some(target) = self.show.level_match.filter(|_| cue.level_match) else {
            return 1.0;
        };
        self.library.get(file).map_or(1.0, |sound| {
            sound.analysis.gain_to(
                target,
                show::LEVEL_MATCH_MAX_BOOST_DB,
                show::LEVEL_MATCH_CEILING_DBFS,
            )
        })
    }

    /// Turns level matching on at `target` LUFS, or off (`None`). Reloads
    /// every pad, which stops any that are playing.
    pub fn set_level_match(&mut self, target: Option<f64>) {
        let target = target
            .filter(|t| t.is_finite())
            .map(|t| t.clamp(-36.0, -6.0));
        if self.show.level_match == target {
            return;
        }
        self.show.level_match = target;
        self.dirty = true;
        let slots: Vec<u32> = self.show.cues.iter().map(|c| c.slot).collect();
        for slot in slots {
            self.load_cue(slot);
        }
    }

    /// How a marker on `from` reaches the pad in `slot`.
    pub(crate) fn pad_target(&self, from: &CueDoc, slot: u32) -> PadTarget {
        match self.show.cue(slot) {
            None => PadTarget::Empty,
            Some(target)
                if target.playlist.is_some()
                    || self.output_index(target) != self.output_index(from) =>
            {
                PadTarget::Elsewhere
            }
            Some(target) => PadTarget::Local {
                fade_in: target.fade_in,
                fade_out: target.fade_out_seconds(),
            },
        }
    }

    /// (referrer, target, how) for every marker acting on one of `slots`.
    fn reach(&self, slots: &[u32]) -> Vec<(u32, u32, PadTarget)> {
        let mut out = Vec::new();
        for cue in &self.show.cues {
            for marker in &cue.markers {
                if let Some(pad) = marker.action.target_pad()
                    && slots.contains(&pad)
                {
                    out.push((cue.slot, pad, self.pad_target(cue, pad)));
                }
            }
        }
        out
    }

    /// After `slots` changed, reloads the cues whose markers now reach
    /// them differently (their timelines bake that in), except those in
    /// `fresh` (just loaded).
    fn reload_if_reach_changed(
        &mut self,
        slots: &[u32],
        before: &[(u32, u32, PadTarget)],
        fresh: &[u32],
    ) {
        let after = self.reach(slots);
        let mut stale: Vec<u32> = before
            .iter()
            .filter(|b| !after.contains(b))
            .chain(after.iter().filter(|a| !before.contains(a)))
            .map(|r| r.0)
            .filter(|r| !fresh.contains(r))
            .collect();
        stale.sort_unstable();
        stale.dedup();
        for slot in stale {
            self.load_cue(slot);
        }
    }

    fn live_for(&mut self, slot: u32) -> Result<(&mut Live<B::Stream>, LoadedCue)> {
        if slot >= self.show.total_slots() {
            return Err(SessionError::InvalidCue(slot));
        }
        let loaded = *self.loaded.get(&slot).ok_or(SessionError::NoOutput)?;
        let live = self.outputs[loaded.output]
            .live
            .as_mut()
            .ok_or(SessionError::NoOutput)?;
        Ok((live, loaded))
    }

    /// Plays a cue from the start (restarting it if playing). Firing an
    /// empty pad does nothing.
    /// Fires a pad, as pressing it does: plays it from the start, or if it
    /// is already playing, releases a vamp or applies its retrigger setting
    /// (restart, stop or fade). Starting a cue fades out others in its
    /// exclusive group and applies its ducking. Firing an empty pad does
    /// nothing.
    pub fn fire_cue(&mut self, slot: u32) -> Result<()> {
        if slot >= self.show.total_slots() {
            return Err(SessionError::InvalidCue(slot));
        }
        let result = self.fire(slot);
        if let Err(e) = &result {
            let title = self
                .show
                .cue(slot)
                .map(|c| c.title.clone())
                .unwrap_or_default();
            self.log_event("error", "fire", format!("Couldn't fire \"{title}\": {e}"));
        }
        result
    }

    /// Plays a cue from `seconds` into its timeline.
    pub fn play_cue_from(&mut self, slot: u32, seconds: f64) -> Result<()> {
        let (live, _) = self.live_for(slot)?;
        let player = PlayerId(slot);
        let position = seconds_to_samples(seconds, live.config.sample_rate);
        // Seek crossfades if it is already playing; play starts it if not.
        live.controller.seek(player, position)?;
        live.controller.play(player)?;
        Ok(())
    }

    /// Stops a cue, fading out over `fade_seconds` (0 = immediately).
    pub fn stop_cue(&mut self, slot: u32, fade_seconds: f64) -> Result<()> {
        self.recent_fires.remove(&slot);
        let (live, _) = self.live_for(slot)?;
        let fade = seconds_to_samples(fade_seconds, live.config.sample_rate);
        for player in [PlayerId(slot), playlist::player_b(slot)] {
            if fade == 0 {
                live.controller.stop(player)?;
            } else if live.controller.is_playing(player) {
                live.controller.fade_out_and_stop(player, fade)?;
            }
        }
        Ok(())
    }

    /// Stops everything on every output.
    pub fn stop_all(&mut self, fade_seconds: f64) -> Result<()> {
        self.recent_fires.clear();
        self.paused_last = None;
        let style = self.show.stop_all_style;
        for live in self.outputs.iter_mut().filter_map(|o| o.live.as_mut()) {
            let fade = seconds_to_samples(fade_seconds, live.config.sample_rate);
            live.controller
                .stop_all_styled(fade, style.volume, style.cutoff_hz)?;
        }
        Ok(())
    }

    pub fn set_master_gain(&mut self, gain: f32) -> Result<()> {
        self.master_gain = gain;
        for live in self.outputs.iter_mut().filter_map(|o| o.live.as_mut()) {
            live.controller.set_master_gain(gain)?;
        }
        Ok(())
    }

    pub fn master_gain(&self) -> f32 {
        self.master_gain
    }

    pub fn cue_state(&self, slot: u32) -> Result<CueState> {
        if slot >= self.show.total_slots() {
            return Err(SessionError::InvalidCue(slot));
        }
        let doc = self.show.cue(slot);
        let mut state = CueState {
            assigned: doc.is_some(),
            looping: doc.is_some_and(|c| c.looping),
            ..CueState::default()
        };
        if let Some(loaded) = self.loaded.get(&slot)
            && let Some(live) = &self.outputs[loaded.output].live
        {
            let playlist = self.playlists.get(&slot);
            let player = playlist.map_or(PlayerId(slot), |p| p.active(slot));
            state.ready = true;
            state.item = playlist.and_then(|p| p.current).map(|i| i as u32);
            state.next_item = playlist.and_then(|p| p.peek_next()).map(|i| i as u32);
            // A playlist pad is playing while either of its players is
            // (during a crossfade, or just before the new song starts).
            state.playing = live.controller.is_playing(player)
                || (playlist.is_some()
                    && live.controller.is_playing(if player.0 < MAX_SLOTS {
                        playlist::player_b(slot)
                    } else {
                        PlayerId(slot)
                    }));
            state.holding = live.controller.is_holding(player);
            state.position_seconds =
                samples_to_seconds(live.controller.position(player), live.config.sample_rate);
            state.duration_seconds = playlist.map_or(loaded.length_seconds, |p| p.item_seconds);
        }
        Ok(state)
    }

    /// Problems with cues (missing files, bad markers), for display.
    pub fn problems(&self) -> &[CueProblem] {
        &self.problems
    }

    /// One-off messages for the operator (failovers, reconnections).
    pub fn take_notices(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notices)
    }

    // ---- Housekeeping -------------------------------------------------

    /// Drains engine events, frees retired audio, and handles device
    /// failures. Call regularly from the UI (e.g. every 30 ms).
    pub fn poll(&mut self) {
        let mut reached = Vec::new();
        for live in self.outputs.iter_mut().filter_map(|o| o.live.as_mut()) {
            while let Some(event) = live.controller.poll_event() {
                match event {
                    Event::Triggered { player, .. } | Event::MarkerReached { player, .. }
                        if player.0 < MAX_SLOTS =>
                    {
                        reached.push(event);
                    }
                    _ => {}
                }
            }
            live.controller.collect_garbage();
        }
        self.handle_marker_events(&reached);
        self.check_glitches();
        self.finish_downloads();
        self.scan_watch_folders();
        self.run_scheduled_fires();
        self.log.source = "auto";
        self.advance_playlists();
        self.log.source = "operator";
        self.update_ducking();
        self.update_log();
        let now = Instant::now();
        for index in 0..self.outputs.len() {
            let failed = self.outputs[index]
                .live
                .as_ref()
                .map(|l| l.stream.status().health() != StreamHealth::Running);
            match failed {
                Some(true) => self.fail_over(index),
                Some(false) => {}
                None => {
                    if self.outputs[index].retry_at.is_some_and(|t| t <= now)
                        && self.open_output(index)
                    {
                        let state = &self.outputs_state()[index];
                        self.notify(format!(
                            "Output \"{}\" is back on \"{}\".",
                            state.name,
                            state.device_name.as_deref().unwrap_or("?")
                        ));
                    }
                }
            }
        }
    }

    /// The device behind output `index` failed: reopen on the next best
    /// device and resume whatever was playing, where it was.
    fn fail_over(&mut self, index: usize) {
        let Some(old) = self.outputs[index].live.take() else {
            return;
        };
        let lost = old.device.name.clone();
        let old_rate = old.config.sample_rate;
        let resume: Vec<(u32, f64)> = self
            .loaded
            .iter()
            .filter(|(_, l)| l.output == index)
            .filter(|(slot, _)| old.controller.is_playing(PlayerId(**slot)))
            .map(|(slot, _)| {
                let position = old.controller.position(PlayerId(*slot));
                (*slot, samples_to_seconds(position, old_rate))
            })
            .collect();
        drop(old);

        let name = self.show.outputs[index].name.clone();
        if self.open_output(index) {
            for (slot, seconds) in resume {
                let _ = self.play_cue_from(slot, seconds);
            }
            let now_on = self.outputs[index]
                .live
                .as_ref()
                .map_or_else(String::new, |l| l.device.name.clone());
            self.notify(format!(
                "Output \"{name}\" lost \"{lost}\"; now playing on \"{now_on}\"."
            ));
        } else {
            self.notify(format!(
                "Output \"{name}\" lost \"{lost}\" and no other device is available. Retrying…"
            ));
        }
    }
}
