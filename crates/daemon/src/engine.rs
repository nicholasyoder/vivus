//! Owns assistant behaviour. A final transcript (or `Ask`) starts a reply: the
//! router runs as a task whose events come back as `Command::Reply`, tagged
//! with a generation so events from a cancelled reply are ignored.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Context;

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot;
use tokio::task::AbortHandle;
use vivus_core::settings::Value as SettingValue;
use vivus_core::{AssistantState, Config, DocumentStore};
use vivus_inference::PermissionPrompt;
use vivus_speech::{Event, Mode};
use zbus::Connection;

use crate::choices::{self, ModelCache};
use crate::clipboard::SharedClipboard;
use crate::conversation::{Exchange, History};
use crate::keyring;
use crate::permission::{self, PermissionDisplay};
use crate::router::{ReplyEvent, Router};
use crate::service;
use crate::settings;
use crate::speaker::Speaker;
use crate::voice::Voice;
use crate::windows::SharedWindows;

/// State read synchronously by D-Bus property/method handlers. Never hold the
/// lock across an await.
#[derive(Default)]
pub struct Shared {
    pub state: AssistantState,
    pub documents: DocumentStore,
    /// The effective config, for `org.vivus.Settings.Get`.
    pub config_json: String,
    pub audio_devices: Vec<vivus_dbus::AudioDevice>,
    /// The input's volume, for `GetInputGain`; negative while unknown.
    pub input_gain: f64,
    /// Active permission prompt `(id, tool, summary, detail)` for `PendingPermission`.
    pub pending_permission: Option<(String, String, String, String)>,
}

/// Where the config lives and what it last contained, to tell our own writes
/// from hand edits.
pub struct ConfigFile {
    pub path: Option<PathBuf>,
    pub text: String,
}

#[derive(Debug)]
pub enum Command {
    ToggleListen,
    StartListening,
    StopListening,
    Ask(String),
    Cancel,
    Quit,
    /// A loaded mic and STT, or TTS and playback, tagged with the load's
    /// generation so a superseded load is dropped.
    VoiceReady(u64, Box<anyhow::Result<Voice>>),
    SpeakerReady(u64, Box<anyhow::Result<Speaker>>),
    /// Speech settings changed a moment ago: reload if nothing newer came since.
    LoadVoice(u64),
    LoadSpeaker(u64),
    Speech(Event),
    /// The spoken reply has finished playing.
    SpeakingFinished,
    /// A window gained focus; its title may be spoken soon.
    WindowFocused(String),
    Reply {
        generation: u64,
        event: ReplyEvent,
    },
    /// `org.vivus.Settings.Set` (`Some`) or `Reset` (`None`).
    EditSetting {
        path: String,
        value: Option<SettingValue>,
        reply: oneshot::Sender<Result<(), String>>,
    },
    /// The config file may have been edited by hand.
    ConfigFileChanged,
    /// Audio sources and sinks, after hotplug or a default change.
    AudioDevices(Vec<vivus_audio::Device>),
    /// `org.vivus.Settings.MeterInput`: send levels for the next while.
    MeterInput,
    /// A metering lease may have run out.
    MeterCheck,
    InputLevel {
        peak: f32,
        clipped: bool,
    },
    /// A source's volume changed (or was first seen).
    SourceVolume {
        name: String,
        volume: f32,
    },
    /// `org.vivus.Settings.SetInputGain`.
    SetInputGain {
        gain: f32,
        reply: oneshot::Sender<Result<(), String>>,
    },
    /// `org.vivus.Settings.ListProviders`.
    ListProviders {
        role: String,
        reply: oneshot::Sender<Result<Vec<vivus_dbus::Choice>, String>>,
    },
    /// `org.vivus.Settings.ListModels`; answered from a task, since remote lists are fetched.
    ListModels {
        role: String,
        provider: String,
        reply: oneshot::Sender<Result<Vec<vivus_dbus::Choice>, String>>,
    },
    /// `org.vivus.Settings.SetApiKey`; stored from a task, since the keyring may prompt.
    SetApiKey {
        provider: String,
        key: String,
        reply: oneshot::Sender<Result<(), String>>,
    },
    /// A provider's key was stored or removed: rebuild what used the old one.
    ApiKeyChanged(String),
    /// `org.vivus.Settings.ApiKeyStatus`.
    ApiKeyStatus {
        provider: String,
        reply: oneshot::Sender<Result<String, String>>,
    },
    /// `org.vivus.Settings.ListVoices`.
    ListVoices {
        provider: String,
        model: String,
        reply: oneshot::Sender<Result<Vec<vivus_dbus::Choice>, String>>,
    },
    /// `org.vivus.Assistant.AnswerPermission`.
    AnswerPermission {
        id: String,
        allow: bool,
    },
}

/// Speech edits often come in pairs (reset the voice, set the model); load once.
const RELOAD_SETTLE: Duration = Duration::from_millis(300);

/// How long one `MeterInput` call keeps levels coming.
const METER_LEASE: Duration = Duration::from_secs(5);

/// Desktop and audio services, each absent if it failed to start.
pub struct Services {
    pub windows: Option<SharedWindows>,
    pub clipboard: Option<SharedClipboard>,
    pub devices: Option<vivus_audio::Devices>,
}

/// A permission prompt currently waiting for the user's yes/no.
struct PendingPermission {
    id: String,
    prompt: PermissionPrompt,
    /// We turned on VAD listening just to hear this answer; stop it afterwards.
    temp_listen: bool,
}

/// The reply in progress.
struct Reply {
    generation: u64,
    /// `None` for a fixed line spoken without the router.
    task: Option<AbortHandle>,
    text: String,
    /// TTS has been given text, so `SpeakingFinished` will follow `end()`.
    speaking: bool,
    /// The request and what the reply has done so far; `None` for a fixed line.
    exchange: Option<Exchange>,
}

pub struct Engine {
    config: Config,
    config_file: ConfigFile,
    conn: Connection,
    tx: UnboundedSender<Command>,
    shared: Arc<Mutex<Shared>>,
    voice: Option<Voice>,
    speaker: Option<Speaker>,
    /// Set while in a listening mode, including while paused during a reply.
    listen_mode: Option<Mode>,
    /// The mic was stopped for a reply because there's no echo cancellation.
    mic_paused: bool,
    /// Built on first use and kept, so its HTTP connection is reused.
    router: Option<Arc<Router>>,
    history: History,
    reply: Option<Reply>,
    generation: u64,
    /// Currently displayed/spoken permission prompt, plus any queued behind it.
    pending_permission: Option<PendingPermission>,
    permission_queue: VecDeque<PermissionPrompt>,
    permission_seq: u64,
    windows: Option<SharedWindows>,
    clipboard: Option<SharedClipboard>,
    audio_devices: Vec<vivus_audio::Device>,
    devices: Option<vivus_audio::Devices>,
    /// Each source's volume by node name.
    source_volumes: HashMap<String, f32>,
    /// Last sent as `InputGainChanged`.
    input_gain: Option<f32>,
    /// Metering until then.
    meter_until: Option<Instant>,
    model_cache: ModelCache,
    /// Latest requested load of each; older results are dropped.
    voice_generation: u64,
    speaker_generation: u64,
}

impl Engine {
    pub fn new(
        config: Config,
        config_file: ConfigFile,
        conn: Connection,
        tx: UnboundedSender<Command>,
        shared: Arc<Mutex<Shared>>,
        services: Services,
    ) -> Self {
        let Services {
            windows,
            clipboard,
            devices,
        } = services;
        Self {
            config,
            config_file,
            conn,
            tx,
            shared,
            voice: None,
            speaker: None,
            listen_mode: None,
            mic_paused: false,
            router: None,
            history: History::default(),
            reply: None,
            generation: 0,
            pending_permission: None,
            permission_queue: VecDeque::new(),
            permission_seq: 0,
            windows,
            clipboard,
            audio_devices: Vec::new(),
            devices,
            source_volumes: HashMap::new(),
            input_gain: None,
            meter_until: None,
            model_cache: ModelCache::default(),
            voice_generation: 0,
            speaker_generation: 0,
        }
    }

    pub async fn run(mut self, mut rx: UnboundedReceiver<Command>) {
        while let Some(cmd) = rx.recv().await {
            let chatty = matches!(
                cmd,
                Command::Speech(Event::Partial(_))
                    | Command::InputLevel { .. }
                    | Command::MeterInput
                    | Command::MeterCheck
                    | Command::SourceVolume { .. }
                    | Command::Reply {
                        event: ReplyEvent::Text(_),
                        ..
                    }
            );
            if !chatty {
                tracing::debug!(?cmd, "command");
            }
            if matches!(cmd, Command::Quit) {
                tracing::info!("quit requested");
                // While the audio threads are all up, so ducked apps get restored.
                let _ = self.cancel_reply().await;
                break;
            }
            if let Err(e) = self.handle(cmd).await {
                tracing::error!("handling command: {e:#}");
            }
        }
    }

    async fn handle(&mut self, cmd: Command) -> zbus::Result<()> {
        match cmd {
            Command::VoiceReady(generation, voice) => {
                if generation == self.voice_generation {
                    self.on_voice_ready(*voice).await?;
                }
            }
            Command::SpeakerReady(generation, speaker) => {
                if generation == self.speaker_generation {
                    self.on_speaker_ready(*speaker).await?;
                }
            }
            Command::LoadVoice(generation) => {
                if generation == self.voice_generation {
                    self.load_voice();
                }
            }
            Command::LoadSpeaker(generation) => {
                if generation == self.speaker_generation {
                    self.load_speaker();
                }
            }
            Command::ListProviders { role, reply } => {
                let r = choices::providers(&self.config, &role);
                let _ = reply.send(r.map_err(|e| format!("{e:#}")));
            }
            Command::ListVoices {
                provider,
                model,
                reply,
            } => {
                let r = choices::voices(&self.config, &provider, &model);
                let _ = reply.send(r.map_err(|e| format!("{e:#}")));
            }
            Command::ListModels {
                role,
                provider,
                reply,
            } => {
                let (config, cache) = (self.config.clone(), self.model_cache.clone());
                tokio::spawn(async move {
                    let r = choices::models(&config, &role, &provider, &cache).await;
                    let _ = reply.send(r.map_err(|e| format!("{e:#}")));
                });
            }
            Command::SetApiKey {
                provider,
                key,
                reply,
            } => {
                let web_spec = (provider == "web")
                    .then(|| vivus_core::keys::web_key_spec(&self.config))
                    .flatten();
                let web_configured = self.config.web.provider.clone();
                let found = self.config.provider(&provider);
                let tx = self.tx.clone();
                tokio::spawn(async move {
                    let r = async {
                        let key = key.trim();
                        keyring::check_key(key)?;
                        let opt = Some(key).filter(|k| !k.is_empty());
                        let to = if provider == "web" {
                            let (keyring_name, var) =
                                web_spec.with_context(|| match web_configured {
                                    Some(p) => format!("web provider `{p}` takes no API key"),
                                    None => "no [web] provider configured".into(),
                                })?;
                            keyring::store_var(&keyring_name, &var, opt).await?
                        } else {
                            let p = found.with_context(|| format!("no provider `{provider}`"))?;
                            keyring::store(&provider, &p, opt).await?
                        };
                        tracing::info!("API key for {provider}: {}", to.as_str());
                        let _ = tx.send(Command::ApiKeyChanged(provider));
                        anyhow::Ok(())
                    }
                    .await;
                    let _ = reply.send(r.map_err(|e| format!("{e:#}")));
                });
            }
            Command::ApiKeyChanged(provider) => {
                self.router = None;
                choices::forget_models(&self.model_cache, &provider);
            }
            Command::ApiKeyStatus { provider, reply } => {
                let r = if provider == "web" {
                    match vivus_core::keys::web_key_spec(&self.config) {
                        Some(_) => Ok(vivus_core::keys::web_api_key(&self.config)
                            .1
                            .as_str()
                            .to_owned()),
                        None => match &self.config.web.provider {
                            Some(p) => Err(format!("web provider `{p}` takes no API key")),
                            None => Err("no [web] provider configured".into()),
                        },
                    }
                } else {
                    match self.config.provider(&provider) {
                        Some(p) => Ok(vivus_core::keys::api_key(&provider, &p)
                            .1
                            .as_str()
                            .to_owned()),
                        None => Err(format!("no provider `{provider}`")),
                    }
                };
                let _ = reply.send(r);
            }
            Command::SpeakingFinished => {
                // A reply still in progress means this is from an older, cancelled one.
                if self.state() == AssistantState::Speaking && self.reply.is_none() {
                    self.after_reply().await?;
                }
            }
            Command::ToggleListen => {
                if self.listen_mode.is_some() {
                    self.stop_listening().await?;
                } else {
                    self.start_listening(Mode::Vad).await?;
                }
            }
            Command::StartListening => self.start_listening(Mode::Hold).await?,
            Command::StopListening => {
                if self.listen_mode == Some(Mode::Hold) {
                    if let Some(v) = &mut self.voice {
                        v.finish();
                    }
                    self.listen_mode = None;
                    // The final transcript arrives as a Speech event.
                    self.set_state(AssistantState::Thinking).await?;
                } else {
                    self.stop_listening().await?;
                }
            }
            Command::Cancel => self.stop_listening().await?,
            Command::WindowFocused(title) => {
                if let Some(s) = &self.speaker {
                    s.prefetch(&title);
                }
            }
            Command::Quit => {} // handled in run()
            Command::AnswerPermission { id, allow } => {
                self.answer_permission(&id, allow).await?;
            }
            Command::Ask(text) => {
                self.transcript("user", &text, true).await?;
                if self.try_answer_permission_text(&text).await? {
                    return Ok(());
                }
                self.respond(&text).await?;
            }
            Command::Speech(event) => self.on_speech(event).await?,
            Command::EditSetting { path, value, reply } => {
                let result = self.edit_setting(&path, value).await;
                if let Err(e) = &result {
                    tracing::info!("setting {path} refused: {e:#}");
                }
                let _ = reply.send(result.map_err(|e| format!("{e:#}")));
            }
            Command::ConfigFileChanged => self.reload_config().await?,
            Command::AudioDevices(list) => self.on_audio_devices(list).await?,
            Command::MeterInput => {
                if self.meter_until.is_none() {
                    tracing::debug!("metering input");
                    if let Some(v) = &mut self.voice {
                        v.set_metering(true);
                    }
                    self.schedule_meter_check(METER_LEASE);
                }
                self.meter_until = Some(Instant::now() + METER_LEASE);
            }
            Command::MeterCheck => {
                if let Some(until) = self.meter_until {
                    let now = Instant::now();
                    if now >= until {
                        tracing::debug!("metering stopped");
                        self.meter_until = None;
                        if let Some(v) = &mut self.voice {
                            v.set_metering(false);
                        }
                    } else {
                        self.schedule_meter_check(until - now);
                    }
                }
            }
            Command::InputLevel { peak, clipped } => {
                if self.meter_until.is_some() {
                    let iface = self
                        .conn
                        .object_server()
                        .interface::<_, service::Settings>(vivus_dbus::PATH)
                        .await?;
                    service::Settings::input_level(iface.signal_emitter(), peak.into(), clipped)
                        .await?;
                }
            }
            Command::SourceVolume { name, volume } => {
                self.source_volumes.insert(name, volume);
                self.update_input_gain().await?;
            }
            Command::SetInputGain { gain, reply } => {
                let result = match (&self.devices, self.input_name()) {
                    (Some(devices), Some(name)) => {
                        devices.set_volume(name, gain.clamp(0.0, 1.0));
                        Ok(())
                    }
                    (None, _) => Err("audio devices are unavailable".into()),
                    (_, None) => Err("no input device".into()),
                };
                let _ = reply.send(result);
            }
            Command::Reply { generation, event } => {
                if self
                    .reply
                    .as_ref()
                    .is_some_and(|r| r.generation == generation)
                {
                    self.on_reply(event).await?;
                }
            }
        }
        Ok(())
    }

    /// The source the mic stream records from: `audio.input` if it's
    /// connected (else WirePlumber has moved us to the default), else the default.
    fn input_name(&self) -> Option<&str> {
        let sources = || {
            self.audio_devices
                .iter()
                .filter(|d| d.direction == vivus_audio::Direction::Source)
        };
        self.config
            .audio
            .input
            .as_deref()
            .filter(|i| sources().any(|d| d.name == *i))
            .or_else(|| sources().find(|d| d.is_default).map(|d| d.name.as_str()))
    }

    /// Emits `InputGainChanged` if the input's volume, or the input, changed.
    async fn update_input_gain(&mut self) -> zbus::Result<()> {
        let gain = self
            .input_name()
            .and_then(|n| self.source_volumes.get(n))
            .copied();
        let same = match (gain, self.input_gain) {
            (Some(a), Some(b)) => (a - b).abs() < 1e-4,
            (a, b) => a.is_none() && b.is_none(),
        };
        if same {
            return Ok(());
        }
        self.input_gain = gain;
        let wire = gain.map_or(-1.0, f64::from);
        self.shared.lock().unwrap().input_gain = wire;
        let iface = self
            .conn
            .object_server()
            .interface::<_, service::Settings>(vivus_dbus::PATH)
            .await?;
        service::Settings::input_gain_changed(iface.signal_emitter(), wire).await
    }

    fn after_settle(&self, cmd: Command) {
        let tx = self.tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(RELOAD_SETTLE).await;
            let _ = tx.send(cmd);
        });
    }

    /// Reopens the mic with a new STT model. The old capture goes first (its
    /// echo canceller's node names would clash), so the mic is off while loading.
    fn load_voice(&mut self) {
        if let Err(e) = choices::check_local(&self.config, "stt") {
            tracing::error!("not reloading speech recognition: {e:#}");
            return;
        }
        tracing::info!("reloading speech recognition");
        self.voice = None;
        let (config, tx) = (self.config.clone(), self.tx.clone());
        let generation = self.voice_generation;
        tokio::task::spawn_blocking(move || {
            let voice = Voice::new(&config, tx.clone());
            let _ = tx.send(Command::VoiceReady(generation, Box::new(voice)));
        });
    }

    /// Loads the new TTS model or voice beside the old one, which keeps
    /// speaking until it's ready.
    fn load_speaker(&mut self) {
        if let Err(e) = choices::check_local(&self.config, "tts") {
            tracing::error!("not reloading speech output: {e:#}");
            return;
        }
        tracing::info!("reloading speech output");
        let (config, tx) = (self.config.clone(), self.tx.clone());
        let generation = self.speaker_generation;
        let rt = tokio::runtime::Handle::current();
        tokio::task::spawn_blocking(move || {
            let speaker = Speaker::new(&config, tx.clone(), &rt);
            let _ = tx.send(Command::SpeakerReady(generation, Box::new(speaker)));
        });
    }

    async fn on_voice_ready(&mut self, voice: anyhow::Result<Voice>) -> zbus::Result<()> {
        let mut v = match voice {
            Ok(v) => v,
            Err(e) => {
                tracing::error!("voice unavailable: {e:#}");
                return Ok(());
            }
        };
        tracing::info!("voice ready");
        v.set_metering(self.meter_until.is_some());
        // After a reload: carry on listening, unless paused for a reply.
        if let Some(mode) = self.listen_mode
            && !self.mic_paused
        {
            v.start(mode);
        }
        self.voice = Some(v);
        Ok(())
    }

    async fn on_speaker_ready(&mut self, speaker: anyhow::Result<Speaker>) -> zbus::Result<()> {
        let s = match speaker {
            Ok(s) => s,
            Err(e) => {
                tracing::error!("speech output unavailable: {e:#}");
                return Ok(());
            }
        };
        tracing::info!("speech output ready");
        // The old one won't report the reply it's playing as finished.
        let speaking = self.speaker.is_some() && self.state() == AssistantState::Speaking;
        if speaking {
            self.cancel_reply().await?;
        }
        self.speaker = Some(s);
        if speaking {
            self.after_reply().await?;
        }
        Ok(())
    }

    fn schedule_meter_check(&self, after: Duration) {
        let tx = self.tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(after).await;
            let _ = tx.send(Command::MeterCheck);
        });
    }

    async fn start_listening(&mut self, mode: Mode) -> zbus::Result<()> {
        // Answering a pending permission prompt by voice (PTT or toggle) keeps
        // the agent run alive; otherwise talking over a reply interrupts it.
        if self.pending_permission.is_some() {
            if let Some(s) = &self.speaker {
                s.stop();
            }
        } else {
            self.cancel_reply().await?;
        }
        let Some(voice) = &mut self.voice else {
            tracing::warn!("listen requested but voice isn't available (see earlier errors)");
            return Ok(());
        };
        voice.start(mode);
        // Push-to-talk: talking starts with the key, not when the VAD notices.
        self.user_talking(mode == Mode::Hold);
        self.listen_mode = Some(mode);
        self.mic_paused = false;
        self.set_state(AssistantState::Listening).await
    }

    async fn stop_listening(&mut self) -> zbus::Result<()> {
        self.cancel_reply().await?;
        self.user_talking(false);
        if let Some(v) = &mut self.voice {
            v.stop();
        }
        self.listen_mode = None;
        self.mic_paused = false;
        self.set_state(AssistantState::Idle).await
    }

    async fn on_speech(&mut self, event: Event) -> zbus::Result<()> {
        match &event {
            Event::SpeechPossible => self.user_talking(true),
            Event::NotSpeech | Event::Final(_) => self.user_talking(false),
            _ => {}
        }
        match event {
            // Pause first, so a cough costs a hiccup rather than the reply.
            Event::SpeechPossible | Event::NotSpeech
                if self.state() == AssistantState::Speaking
                    && self.listen_mode == Some(Mode::Vad) =>
            {
                if let Some(s) = &self.speaker {
                    if event == Event::SpeechPossible {
                        tracing::debug!("possible speech: pausing");
                        s.pause();
                    } else {
                        tracing::debug!("not speech: resuming");
                        s.resume();
                    }
                }
            }
            Event::SpeechPossible | Event::NotSpeech => {}
            Event::SpeechStarted => {
                // While waiting on a permission prompt, keep the agent alive and
                // only silence the spoken question so the user can answer it.
                if self.pending_permission.is_some() {
                    if let Some(s) = &self.speaker {
                        s.stop();
                    }
                    self.set_state(AssistantState::Listening).await?;
                } else {
                    // Barge-in: talking over a reply (or its thinking) drops it.
                    let busy = self.reply.is_some() || self.state() == AssistantState::Speaking;
                    if busy && self.listen_mode == Some(Mode::Vad) {
                        tracing::info!("barge-in: speech during {}", self.state());
                        self.cancel_reply().await?;
                        self.set_state(AssistantState::Listening).await?;
                    }
                }
            }
            Event::Partial(text) => self.transcript("user", &text, false).await?,
            Event::Final(text) if text.is_empty() || self.config.debug.transcribe_only => {
                if !text.is_empty() {
                    tracing::info!("heard (transcribe only): {text}");
                }
                self.transcript("user", &text, true).await?;
                if self.listen_mode.is_none() {
                    if self.pending_permission.is_some() {
                        self.set_state(AssistantState::Thinking).await?;
                    } else {
                        self.set_state(AssistantState::Idle).await?;
                    }
                }
            }
            Event::Final(text) => {
                tracing::info!("heard: {text}");
                if let Some(s) = &self.speaker {
                    // Names the user says tend to come back in the reply.
                    s.prefetch(&text);
                }
                self.transcript("user", &text, true).await?;
                if self.try_answer_permission_text(&text).await? {
                    return Ok(());
                }
                self.respond(&text).await?;
            }
        }
        Ok(())
    }

    async fn respond(&mut self, text: &str) -> zbus::Result<()> {
        self.cancel_reply().await?;
        self.set_state(AssistantState::Thinking).await?;

        let router = match self.router() {
            Ok(r) => r,
            Err(e) => {
                tracing::error!("router unavailable: {e:#}");
                return self
                    .say_only("I can't answer yet: no language model is set up.")
                    .await;
            }
        };
        self.generation += 1;
        let generation = self.generation;
        let conv = &self.config.conversation;
        let history = self.history.recent(
            conv.max_turns,
            Duration::from_secs_f32(conv.forget_after_minutes.max(0.0) * 60.0),
        );
        let (tx, shared, text) = (self.tx.clone(), self.shared.clone(), text.to_owned());
        let exchange = Exchange {
            user: text.clone(),
            ..Default::default()
        };
        let task = tokio::spawn(async move {
            router
                .respond(&text, &history, &shared, |event| {
                    let _ = tx.send(Command::Reply { generation, event });
                })
                .await;
        });
        self.reply = Some(Reply {
            generation,
            task: Some(task.abort_handle()),
            text: String::new(),
            speaking: false,
            exchange: Some(exchange),
        });
        Ok(())
    }

    fn router(&mut self) -> anyhow::Result<Arc<Router>> {
        if self.router.is_none() {
            let mut router = Router::from_config(&self.config)?;
            router.windows = self.windows.clone();
            router.clipboard = self.clipboard.clone();
            self.router = Some(Arc::new(router));
        }
        Ok(self.router.clone().unwrap())
    }

    async fn edit_setting(
        &mut self,
        path: &str,
        value: Option<SettingValue>,
    ) -> anyhow::Result<()> {
        let file = self
            .config_file
            .path
            .clone()
            .context("no config path (HOME is unset)")?;
        // Edit what's on disk now, in case a hand edit hasn't been reloaded yet.
        let current = Config::read(&file)?;
        let removing = match path.split_once('.') {
            Some(("providers", name)) if value.is_none() && !name.contains('.') => {
                self.config.provider(name).map(|p| (name.to_owned(), p))
            }
            _ => None,
        };
        let (text, config) = vivus_core::settings::edit(&current, &file, path, value)?;
        choices::check_edit(&config, path)?;
        settings::write(&file, &text)?;
        self.config_file.text = text;
        // A removed provider's key goes too.
        if let Some((name, provider)) = removing
            && vivus_core::keys::key_var(&name, &provider).is_some()
        {
            tokio::spawn(async move {
                if let Err(e) = keyring::store(&name, &provider, None).await {
                    tracing::warn!("removing the API key of {name}: {e:#}");
                }
            });
        }
        Ok(self.apply_config(config).await?)
    }

    async fn reload_config(&mut self) -> zbus::Result<()> {
        let Some(file) = &self.config_file.path else {
            return Ok(());
        };
        let text = match Config::read(file) {
            Ok(t) => t,
            Err(e) => {
                tracing::warn!("{e}");
                return Ok(());
            }
        };
        if text == self.config_file.text {
            return Ok(());
        }
        self.config_file.text = text;
        match Config::parse(&self.config_file.text, file) {
            Ok(config) => self.apply_config(config).await,
            Err(e) => {
                tracing::warn!("config has errors, keeping the last good one: {e}");
                Ok(())
            }
        }
    }

    async fn apply_config(&mut self, config: Config) -> zbus::Result<()> {
        let paths = vivus_core::settings::changed_paths(&self.config, &config);
        if paths.is_empty() {
            return Ok(());
        }
        tracing::info!("config changed: {}", paths.join(", "));
        let later: Vec<_> = paths
            .iter()
            .filter(|p| settings::needs_restart(p))
            .cloned()
            .collect();
        if !later.is_empty() {
            tracing::info!("applies after restart: {}", later.join(", "));
        }
        // Rebuilt from the new config on the next turn.
        if paths.iter().any(|p| {
            ["roles.", "providers.", "claude_code.", "web."]
                .iter()
                .any(|s| p.starts_with(s))
        }) {
            self.router = None;
        }
        for name in paths.iter().filter_map(|p| p.strip_prefix("providers.")) {
            choices::forget_models(&self.model_cache, name.split('.').next().unwrap());
        }
        let resolved =
            |c: &Config, role| choices::check_local(c, role).map_err(|e| format!("{e:#}"));
        let reload_voice = resolved(&self.config, "stt") != resolved(&config, "stt")
            || paths.iter().any(|p| p == "audio.record_utterances");
        let reload_speaker = resolved(&self.config, "tts") != resolved(&config, "tts");
        self.shared.lock().unwrap().config_json = config.to_json();
        self.config = config;
        if reload_voice {
            self.voice_generation += 1;
            self.after_settle(Command::LoadVoice(self.voice_generation));
        }
        if reload_speaker {
            self.speaker_generation += 1;
            self.after_settle(Command::LoadSpeaker(self.speaker_generation));
        }
        let changed = |key: &str| paths.iter().any(|p| p == key);
        if paths.iter().any(|p| settings::reopens_mic(p))
            && let Some(v) = &mut self.voice
        {
            v.reconnect(&self.config.audio);
        }
        if changed("audio.input") {
            self.update_input_gain().await?;
        }
        if changed("audio.end_of_turn_silence")
            && let Some(v) = &self.voice
        {
            v.set_end_of_turn_silence(self.config.audio.end_of_turn_silence);
        }
        if let Some(s) = &mut self.speaker {
            let audio = &self.config.audio;
            if changed("audio.duck_volume") {
                s.set_duck_volume(audio.duck_volume);
            }
            if changed("audio.speech_volume") {
                s.set_volume(audio.speech_volume);
            }
        }
        if changed("audio.output") && self.speaker.is_some() {
            // The new stream won't report the old reply finishing.
            let speaking = self.state() == AssistantState::Speaking;
            if speaking {
                self.cancel_reply().await?;
            }
            let output = self.config.audio.output.clone();
            self.speaker.as_mut().unwrap().set_output(output);
            if speaking {
                self.after_reply().await?;
            }
        }
        let iface = self
            .conn
            .object_server()
            .interface::<_, service::Settings>(vivus_dbus::PATH)
            .await?;
        service::Settings::changed(iface.signal_emitter(), &paths).await
    }

    async fn on_audio_devices(&mut self, list: Vec<vivus_audio::Device>) -> zbus::Result<()> {
        let present = |devs: &[vivus_audio::Device], name: &str| {
            devs.iter()
                .any(|d| d.name == name && d.direction == vivus_audio::Direction::Source)
        };
        // A stream whose target vanished stays on the fallback device; move it back.
        if let Some(input) = &self.config.audio.input
            && present(&list, input)
            && !present(&self.audio_devices, input)
            && !self.audio_devices.is_empty()
            && let Some(v) = &mut self.voice
        {
            tracing::info!("input {input} is back");
            v.reconnect(&self.config.audio);
        }
        let wire: Vec<vivus_dbus::AudioDevice> = list
            .iter()
            .map(|d| {
                (
                    d.name.clone(),
                    d.description.clone(),
                    d.is_default,
                    d.direction.as_str().into(),
                )
            })
            .collect();
        tracing::debug!("audio devices: {wire:?}");
        self.shared.lock().unwrap().audio_devices = wire.clone();
        self.audio_devices = list;
        self.update_input_gain().await?;
        let iface = self
            .conn
            .object_server()
            .interface::<_, service::Settings>(vivus_dbus::PATH)
            .await?;
        service::Settings::audio_devices_changed(iface.signal_emitter(), &wire).await
    }

    async fn on_reply(&mut self, event: ReplyEvent) -> zbus::Result<()> {
        match event {
            ReplyEvent::Text(t) => {
                let not_speaking = self.state() != AssistantState::Speaking;
                let reply = self.reply.as_mut().unwrap();
                reply.text.push_str(&t);
                let start = (!reply.speaking || not_speaking) && !reply.text.trim().is_empty();
                let text = reply.text.trim().to_owned();
                if let Some(speaker) = &self.speaker {
                    if start {
                        // Without echo cancellation the mic would hear the reply.
                        if let (Some(_), Some(voice)) = (self.listen_mode, &mut self.voice)
                            && !voice.echo_cancelled()
                        {
                            voice.stop();
                            self.mic_paused = true;
                        }
                        self.reply.as_mut().unwrap().speaking = true;
                        self.set_state(AssistantState::Speaking).await?;
                    }
                    speaker.say(&t);
                }
                if !text.is_empty() {
                    self.transcript("assistant", &text, false).await?;
                }
            }
            ReplyEvent::Flush => {
                if let Some(speaker) = &self.speaker {
                    speaker.flush();
                }
            }
            ReplyEvent::Acted(result) => {
                if let Some(ex) = &mut self.reply.as_mut().unwrap().exchange {
                    ex.actions.push(result);
                }
            }
            ReplyEvent::Document(doc) => {
                if let Some(ex) = &mut self.reply.as_mut().unwrap().exchange {
                    ex.documents.push(doc.id.clone());
                }
                self.document_changed(&doc).await?;
                self.request_sidebar("show").await?;
            }
            ReplyEvent::Permission(prompt) => {
                self.on_permission(prompt).await?;
            }
            ReplyEvent::Done => {
                self.clear_permissions().await?;
                let reply = self.reply.take().unwrap();
                self.transcript("assistant", reply.text.trim(), true)
                    .await?;
                if let Some(mut ex) = reply.exchange {
                    ex.reply = reply.text.trim().to_owned();
                    self.history.push(ex);
                }
                match &self.speaker {
                    Some(speaker) if reply.speaking => speaker.end(),
                    _ => self.after_reply().await?,
                }
            }
        }
        Ok(())
    }

    /// Shows and speaks a permission prompt, or queues it if one is already up.
    async fn on_permission(&mut self, prompt: PermissionPrompt) -> zbus::Result<()> {
        if self.pending_permission.is_some() {
            self.permission_queue.push_back(prompt);
            return Ok(());
        }
        self.permission_seq += 1;
        let id = format!("perm-{}", self.permission_seq);
        let PermissionDisplay {
            tool,
            summary,
            detail,
            spoken,
        } = permission::describe(&prompt.tool_name, &prompt.input);
        tracing::info!("permission prompt {id} ({tool}): {summary}");
        // If we aren't already listening and echo cancellation is on, open the
        // mic briefly so the user can say "yes" / "no" without pressing a key.
        let mut temp_listen = false;
        if self.listen_mode.is_none()
            && let Some(voice) = &mut self.voice
            && voice.echo_cancelled()
        {
            voice.start(Mode::Vad);
            self.listen_mode = Some(Mode::Vad);
            self.mic_paused = false;
            temp_listen = true;
        }
        self.pending_permission = Some(PendingPermission {
            id: id.clone(),
            prompt,
            temp_listen,
        });
        self.shared.lock().unwrap().pending_permission =
            Some((id.clone(), tool.clone(), summary.clone(), detail.clone()));
        let iface = self.assistant().await?;
        service::Assistant::permission_requested(
            iface.signal_emitter(),
            &id,
            &tool,
            &summary,
            &detail,
        )
        .await?;
        self.request_sidebar("show").await?;
        if let Some(speaker) = &self.speaker {
            if let (Some(_), Some(voice)) = (self.listen_mode, &mut self.voice)
                && !voice.echo_cancelled()
            {
                voice.stop();
                self.mic_paused = true;
            }
            self.set_state(AssistantState::Speaking).await?;
            speaker.say(&spoken);
            speaker.flush();
        }
        Ok(())
    }

    /// If a permission prompt is waiting and `text` is a clear yes/no, answer
    /// it and return `true` so it isn't sent to the router as a new request.
    async fn try_answer_permission_text(&mut self, text: &str) -> zbus::Result<bool> {
        let Some(id) = self.pending_permission.as_ref().map(|p| p.id.clone()) else {
            return Ok(false);
        };
        let Some(allow) = permission::parse_spoken_answer(text) else {
            return Ok(false);
        };
        self.answer_permission(&id, allow).await?;
        Ok(true)
    }

    async fn answer_permission(&mut self, id: &str, allow: bool) -> zbus::Result<()> {
        let matches = self.pending_permission.as_ref().is_some_and(|p| p.id == id);
        if !matches {
            return Ok(());
        }
        let pending = self.pending_permission.take().unwrap();
        self.shared.lock().unwrap().pending_permission = None;
        if let Some(speaker) = &self.speaker {
            speaker.stop();
        }
        if pending.temp_listen {
            if let Some(voice) = &mut self.voice {
                voice.stop();
            }
            self.listen_mode = None;
            self.mic_paused = false;
        }
        tracing::info!(
            "permission prompt {}: {}",
            pending.id,
            if allow { "allowed" } else { "denied" }
        );
        if allow {
            pending.prompt.allow();
        } else {
            pending.prompt.deny("The user denied this action.");
        }
        let iface = self.assistant().await?;
        service::Assistant::permission_resolved(iface.signal_emitter(), &pending.id).await?;
        if let Some(next) = self.permission_queue.pop_front() {
            Box::pin(self.on_permission(next)).await?;
        } else if self.reply.is_some() {
            self.set_state(AssistantState::Thinking).await?;
        }
        Ok(())
    }

    /// Denies and clears any pending/queued permission prompts (on cancel or done).
    async fn clear_permissions(&mut self) -> zbus::Result<()> {
        self.permission_queue.clear();
        let Some(pending) = self.pending_permission.take() else {
            return Ok(());
        };
        self.shared.lock().unwrap().pending_permission = None;
        if pending.temp_listen {
            if let Some(voice) = &mut self.voice {
                voice.stop();
            }
            self.listen_mode = None;
            self.mic_paused = false;
        }
        pending.prompt.deny("The request was cancelled.");
        let iface = self.assistant().await?;
        service::Assistant::permission_resolved(iface.signal_emitter(), &pending.id).await
    }

    /// A fixed spoken line outside the router (e.g. when it isn't configured).
    async fn say_only(&mut self, line: &str) -> zbus::Result<()> {
        self.generation += 1;
        let generation = self.generation;
        self.reply = Some(Reply {
            generation,
            task: None,
            text: String::new(),
            speaking: false,
            exchange: None,
        });
        self.on_reply(ReplyEvent::Text(line.into())).await?;
        self.on_reply(ReplyEvent::Done).await
    }

    /// Back to listening in conversation mode, else idle.
    async fn after_reply(&mut self) -> zbus::Result<()> {
        match (self.listen_mode, &mut self.voice) {
            (Some(mode), Some(voice)) => {
                // Restarting would drop speech already in progress.
                if std::mem::take(&mut self.mic_paused) {
                    voice.start(mode);
                }
                self.set_state(AssistantState::Listening).await
            }
            _ => self.set_state(AssistantState::Idle).await,
        }
    }

    fn user_talking(&self, talking: bool) {
        if let Some(s) = &self.speaker {
            s.user_talking(talking);
        }
    }

    /// Drops the reply in progress: the LLM request closes and TTS goes quiet.
    /// The history notes it was cut off.
    async fn cancel_reply(&mut self) -> zbus::Result<()> {
        self.clear_permissions().await?;
        match self.reply.take() {
            Some(reply) => {
                if let Some(task) = reply.task {
                    task.abort();
                }
                if let Some(mut ex) = reply.exchange {
                    ex.reply = reply.text.trim().to_owned();
                    ex.interrupted = true;
                    self.history.push(ex);
                }
            }
            // Finished generating but still being spoken.
            None if self.state() == AssistantState::Speaking => self.history.interrupt_last(),
            None => {}
        }
        if let Some(s) = &self.speaker {
            s.stop();
        }
        Ok(())
    }

    fn state(&self) -> AssistantState {
        self.shared.lock().unwrap().state
    }

    async fn set_state(&self, state: AssistantState) -> zbus::Result<()> {
        {
            let mut shared = self.shared.lock().unwrap();
            if shared.state == state {
                return Ok(());
            }
            shared.state = state;
        }
        tracing::info!("state: {state}");
        let iface = self.assistant().await?;
        iface
            .get()
            .await
            .state_changed(iface.signal_emitter())
            .await
    }

    async fn transcript(&self, role: &str, text: &str, is_final: bool) -> zbus::Result<()> {
        let iface = self.assistant().await?;
        service::Assistant::transcript(iface.signal_emitter(), role, text, is_final).await
    }

    async fn request_sidebar(&self, action: &str) -> zbus::Result<()> {
        let iface = self.assistant().await?;
        service::Assistant::sidebar_visibility_requested(iface.signal_emitter(), action).await
    }

    async fn document_changed(&self, doc: &vivus_core::Document) -> zbus::Result<()> {
        let iface = self
            .conn
            .object_server()
            .interface::<_, service::Documents>(vivus_dbus::PATH)
            .await?;
        service::Documents::document_changed(
            iface.signal_emitter(),
            &doc.id,
            &doc.title,
            &doc.markdown,
        )
        .await
    }

    async fn assistant(
        &self,
    ) -> zbus::Result<zbus::object_server::InterfaceRef<service::Assistant>> {
        self.conn
            .object_server()
            .interface::<_, service::Assistant>(vivus_dbus::PATH)
            .await
    }
}
