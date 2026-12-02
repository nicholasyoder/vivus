# Roadmap

Goal: talk to your Linux desktop like a capable person next to you. See
[vision.md](vision.md) for the vision and principles.

**How to use this file.** Each unchecked item is sized for roughly one working
session. Pick the first unchecked item in the current sub-phase (unless there's a
reason to jump), do it, then check it off with the date and commit in the same
commit as the work. Checked items stay where they are. Design detail belongs in the linked topic docs, not here.
New work discovered along the way gets a new line item.

## Phase 1: Voice loop and sidebar ← current

Talking to the computer works smoothly for questions and basic app control,
using only standard protocols. Sub-phases are ordered by need: what makes
everyday use work comes first, then smarter answers, then polish.

### 1a: Working loop

- [x] Project skeleton: Cargo workspace, D-Bus contract, `vivusctl`, Widgets sidebar (2026-11-20, `5bc6738`)
- [x] `vivus-inference`: OpenAI-compatible streaming chat client with tool calls (2026-11-23, `696b45d`) — [inference.md](inference.md)
- [x] Smoke-test the client against Groq and nano-gpt with real keys (`--example chat`) (2026-11-23, `658a656`) — [inference.md](inference.md#smoke-test-2026-11-23)
- [x] Voice input: PipeWire capture, Silero VAD, local streaming STT, live transcript in the sidebar (2026-11-23, `ffd138c`) — [speech.md](speech.md)
- [x] Local TTS (Kitten / Kokoro via sherpa-onnx) with PipeWire playback, fed one sentence at a time; `speaking` state (2026-11-23, `3d66e65`) — [speech.md](speech.md#tts)
- [x] Router: one streaming call; content is speech and streams into TTS; `show` / `escalate` tools; the speech-vs-sidebar rules (numbers as words until normalization lands) (2026-11-24, `cabb729`) — [inference.md](inference.md#routing)
- [x] Escalation to `answer` and `agent`, including the Claude Code provider; canned filler when the router escalates silently (2026-11-24, `0e169fb`) — [inference.md](inference.md#escalation)

### 1b: Speaking well

- [x] TTS text normalization: numbers, times, dates, units, currency, acronyms, abbreviations, URLs (all dropped today); log remaining OOV words (2026-11-24, `0d464b7`) — [speech.md](speech.md#out-of-lexicon-words)
- [x] Own phonemizer: lexicon lookup in Rust, `phoneme_codepoints` to sherpa; ARPAbet pronunciation file (learned + user entries) converted per model; `-s`/`-ed`/`-ing` suffix rules (Kokoro lacks many inflections) (2026-11-24, `342b76f`) — [speech.md](speech.md#out-of-lexicon-words)
- [x] LLM pronunciation lookup for OOV words, started while the reply streams; cached in the learned lexicon; idle prefetch of app names and transcripts (2026-11-24, `aeae4c1`) — [speech.md](speech.md#out-of-lexicon-words)
- [x] Echo cancellation (auto-loaded PipeWire `module-echo-cancel`, monitor mode so music is cancelled too) and barge-in: possible speech pauses TTS, confirmed speech cancels TTS and LLM (2026-11-24, `4ac2343`) — [speech.md](speech.md#barge-in)
- [x] Try echo cancellation and barge-in in a real room, with music; tune `min_speech_possible` (works; default kept) (2026-11-24, `14f11db`) — [speech.md](speech.md#barge-in)
- [x] Capture downmixes all channels (a stereo mic currently links only `FL`) (2026-11-24, `e85b370`)
- [x] Speech on both speakers (`MONO` channel position), louder TTS (levelled to ~-16 LUFS), other apps ducked while speaking (2026-11-24, `e85b370`) — [speech.md](speech.md#tts)
- [x] STT fixes from real use: streaming edge padding, `parakeet-tdt-0.6b` as standard tier, one-word barge-in (2026-11-24, `e5bdfa3`, `65c1a75`, `492159f`) — [speech.md](speech.md#tiers)
- [x] `[audio] record_utterances`: save each utterance as heard, with its transcript (2026-11-24, `4189315`) — [speech.md](speech.md#recording-utterances)
- [x] Echo cancellation quality: stereo reference, no noise suppression, duck other apps while the user talks; bench in `scripts/aec-bench/` (2026-11-24, `113e991`) — [speech.md](speech.md#echo-cancellation-quality)
- [x] Keep the mic and canceller warm between listens: `[audio] keep_mic_open` (onboard inputs' wake-up thump clipped the first ~1.5 s) (2026-11-24, `10e3f6d`) — [speech.md](speech.md#keeping-the-mic-warm)

### 1c: Basic desktop control

- [x] App launching: parse `.desktop` files, fuzzy-match the spoken name, launch with an `xdg-activation` token (2026-11-24, `f240169`) — [desktop-control.md](desktop-control.md#app-launching)
- [x] Windows: list, switch/close/minimize with `wlr-foreign-toplevel-management` (read-only `ext-foreign-toplevel-list-v1` fallback); open windows as router context; prefetch focused titles (2026-11-24, `35d7f01`) — [desktop-control.md](desktop-control.md#windows)
- [x] Push-to-talk, toggle-listen and toggle-sidebar through the `GlobalShortcuts` portal (`vivusctl` stays the fallback) (2026-11-24, `f457e51`) — [desktop-control.md](desktop-control.md#global-shortcuts)
- [x] Clipboard read/write via `wlr-data-control`: `get_clipboard` / `set_clipboard` tools; password-manager secrets never read (2026-11-24, `d949ce7`) — [desktop-control.md](desktop-control.md#clipboard)

### 1d: Everyday setup

- [x] Install and autostart (no systemd unit); `.desktop` entry `org.vivus.Vivus` (portal and sidebar app ID); `vivusctl models list|fetch` replaces `scripts/fetch-models.sh` (2026-11-24, `cd69692`) — [README](../README.md#install)
- [x] `org.vivus.Settings` D-Bus interface (`Get`/`Set`/`Reset`/`Changed`); daemon writes config with `toml_edit`, watches the file and reloads live; `vivusctl settings` (2026-11-24, `5a7ea5c`) — [settings.md](settings.md#d-bus)
- [x] Audio device listing and hotplug from the PipeWire registry; switch input without restarting the daemon (2026-11-24, `fe8d56c`) — [settings.md](settings.md#audio-devices)
- [x] Settings window (its own toplevel): input/output device pickers, mic level meter with a clip indicator, end-of-turn silence, speech volume, duck volume; all applied live (2026-11-24, `e4be0e9`) — [settings.md](settings.md#settings-window)
- [x] Mic gain slider in Settings (the input's PipeWire volume, saved by WirePlumber; follows other apps' changes); level meter turns red when it clips (2026-11-24, `28ea698`) — [settings.md](settings.md#input-gain)
- [x] Per-role provider and model pickers (`ListModels`: local models on disk, remote via `/models`), TTS voice; STT/TTS changes reload live (2026-11-25, `e56a4a3`) — [settings.md](settings.md#roles-and-providers)
- [x] API keys from the settings window: stored in the Secret Service, `.env` fallback without a keyring; never sent back over D-Bus; key status per provider (2026-11-25, `7a44fe4`) — [settings.md](settings.md#api-keys)
- [x] Add/remove OpenAI-compatible providers in the settings window (name, base URL, key); built-in `openai`, `nano-gpt`, `groq`, `local-speech` and `claude-code` present without config (2026-11-25, `a1b7442`) — [settings.md](settings.md#providers)
- [x] Drop the built-in providers again; presets (OpenAI, Groq, NanoGPT, Claude Code) in the Add row instead (2026-11-25, `65cced5`) — [settings.md](settings.md#providers)
- [x] Config format: `[providers]` for API providers only (no `kind`); `[speech]` and `[claude_code]` sections; speech roles name no provider; `ListProviders` returns labels (2026-11-25, `6287539`) — [settings.md](settings.md#providers)

### 1e: Smarter answers

- [x] Conversation memory: rolling history so follow-ups work; sliding window bounded by turns, characters and idle time (2026-11-25, `91fe492`) — [inference.md](inference.md#conversation-memory)
- [x] Claude Code runs in its own workspace (`CLAUDE.md`, `scripts/`) with `--add-dir $HOME` and `--permission-mode auto`, so Bash and edits aren't all denied (2026-11-25, `180a6ff`) — [inference.md](inference.md#claude-code-workspace)
- [x] Claude Code permission prompts go to the user: daemon serves a `--permission-prompt-tool`; sidebar and spoken "Claude wants to run X — OK?" for what auto mode won't decide (2026-11-25, `0aa603a`) — [inference.md](inference.md#claude-code-workspace)
- [x] Context providers: time/date, locale, active window, clipboard (2026-11-28, `5c9df44`) — [architecture.md](architecture.md#daemon-internals)
- [x] `web_search` and `fetch_url` with a configurable provider; sourced sidebar documents (2026-12-02, `2a377b8`) — [inference.md](inference.md#web-access)
- [ ] Rate limits: retry a 429 that asks for a short wait (Groq's free tier says "try again in 2 s") instead of apologising
- [ ] Long escalations: `thinking` state after the filler, a spoken progress line for agent runs past ~15 s — [inference.md](inference.md#escalation)

### 1f: Polish

- [ ] Semantic end-of-turn check on partials, so the silence threshold can shrink; start the router speculatively — [speech.md](speech.md#turn-detection)
- [ ] Local neural G2P as the offline / over-deadline fallback for OOV words — [speech.md](speech.md#out-of-lexicon-words)
- [ ] Remote STT provider (Groq Whisper, final-only) so `stt` has two providers
- [ ] Sidebar polish: document history UX, code blocks, images, show/hide behaviour
- [ ] Pronunciation lookups follow a live `roles.router` change (they keep the model the speaker loaded with) — [speech.md](speech.md#out-of-lexicon-words)
- [ ] Benchmark the light tier on a 4-core laptop with no GPU; settle the default STT/TTS models — [speech.md](speech.md#tiers)

### Phase 1 is done when

- [ ] "What time is it?" gets spoken audio in under ~1 s from the end of speech (remote inference)
- [ ] "What's the latest news about AI?" says a filler line at once, then a spoken summary, with a sourced sidebar document
- [ ] "Open my browser", "switch to my file manager", "close this" work on Biome and on sway or Hyprland
- [ ] Interrupting mid-reply stops it within ~200 ms
- [ ] Every inference role can be switched between at least two providers using only the config file
- [ ] The light tier holds a normal conversation on a 4-core laptop with no GPU

## Phase 2: Screen awareness and deeper control

Understand what's on screen and act inside apps. Design: [screen-awareness.md](screen-awareness.md).

- [ ] AT-SPI text and tree for the active window
- [ ] Single-window screenshot (`ext-image-copy-capture-v1`) plus OCR or the `vision` role
- [ ] "What's this error?": active window → its text → explanation and fix in the sidebar
- [ ] Custom protocol prototype (socket IPC behind a backend interface): window → client PID, global geometry, stacking, output; Biome side
- [ ] Freeze the custom protocol as Wayland XML in `protocol/`, documented for other compositors
- [ ] Input injection (virtual keyboard/pointer or libei); needs Biome work
- [ ] AT-SPI actions (press, fill in, menu paths), screenshot-and-click as fallback
- [ ] `agent` role for multi-step tasks, with confirmation for destructive or outward-facing actions
- [ ] Long-term memory: compact older turns into summaries and keep memory files / a searchable store the router can query; built and maintained while idle so replies aren't slowed — [inference.md](inference.md#conversation-memory)

**Done when:** "what's this error?" works for a terminal, a browser and an IDE;
"click Save", "type my email address here", "go to the next tab" work in common
GTK/Qt/Firefox apps; Biome implements the custom protocol and it's documented
well enough for a sway/Hyprland developer.

## Phase 3: Gaze tracking (optional)

Resolve "this/that" with where you're looking. Only ship it if it clearly beats
the active window alone. Design and research: [gaze.md](gaze.md).

- [ ] `vivus-gaze` prototype (MediaPipe face and iris landmarks); measure accuracy on the dev webcam
- [ ] Silent calibration from mouse clicks
- [ ] Fixation history aligned with "this/that" in the transcript → ranked candidate windows
- [ ] Blind A/B test against active-window-only

## Open questions

- Is ~1 s from end of speech to audio realistic for normal replies? Measure once the loop runs.

- Wake word as well as push-to-talk? Probably later and optional.
- Should the router have a small local fallback for offline use? (Speech is already local.)
- How much sidebar history to keep, and where (documents and conversation are in memory only today).
- Which actions need spoken or visual confirmation, and how to keep screen or web text from triggering actions (treat it as data; confirm what it suggests).

## Decided

- Web tools (`web_search` with Brave/Tavily/SearXNG/NanoGPT, plus SSRF-guarded `fetch_url`) go to escalated OpenAI-compatible `answer`/`agent` roles so the router stays fast and lean (falling back to the router only when `answer` is unset); web content is framed as untrusted data, and sidebar documents created after web calls automatically append a `### Sources` section if the model omits links (2026-12-02).
- Clipboard context is type-only (`empty`, `contains text`, `secret`, or MIME type) from the Wayland offer's announced types — never reads clipboard text proactively, so private text doesn't leak on unrelated requests and no request stalls on a slow owner; full text stays on-demand via `get_clipboard` (2026-11-28).
- Claude Code runs in auto permission mode in its own workspace; permission flags go on the command line, since Claude Code ignores parts of an untrusted directory's settings (2026-11-25).
- Conversation memory is a sliding window of recent exchanges (turns, character budget, idle reset), not summarization or retrieval; documents enter the prompt as a list plus the newest one's text (2026-11-25).
- `[providers]` holds only API providers (added from Settings, with presets); local speech (`[speech]`, the unset stt/tts provider) and Claude Code (`[claude_code]`, provider `claude-code`) are always there and aren't listed (2026-11-25).
- API keys never go in `config.toml`, and they're managed from the settings window rather than by hand-editing `.env` (2026-11-25).
- API keys are stored in the Secret Service (keyring), falling back to a daemon-written `~/.config/vivus/.env` (0600) when no keyring is running (2026-11-25).

- Settings get their own normal window, not a page in the layer-shell sidebar (2026-11-24).
- No systemd user unit: the daemon and sidebar start from the session's autostart, which fits any desktop (2026-11-24).
- Phase 1 is split into need-ordered sub-phases instead of categories; speech quality comes next, smarter answers (memory, context, web, long escalations) after basic desktop control and setup (2026-11-24).
- The router's spoken reply is its streamed text content, not a `speak` tool: providers send tool arguments in one final chunk (2026-11-23).
- OpenAI-compatible client is our own `reqwest` + SSE code, not `async-openai`, for quirk tolerance and raw tool-argument deltas (2026-11-23).
- Inference before the rest of the voice items, to get the live STT → LLM → TTS loop working first (2026-11-23).
- OOV pronunciations come mainly from LLM lookup, cached; user entries override. A first sentence may wait a few seconds for a lookup (2026-11-23).

- Sidebar uses Qt Widgets + QSS, not QML, so Forest's QSS themes can style it (2026-11-20).
- Speech (VAD/STT/TTS) is local by default; LLM roles are remote by default (2026-11-23).
- Windows come from wlr-foreign-toplevel alone, falling back to ext-foreign-toplevel-list; the two are never paired, since neither protocol links its handles to the other's (2026-11-24).
- The mic stays open while the daemon runs (`keep_mic_open`, audio dropped until listening), not a WirePlumber no-suspend rule: works with no setup; the mic-in-use indicator stays on (2026-11-24).
- STT always uses the echo-cancelled signal, never the raw mic: the raw mic transcribes music slightly better but would hear podcasts, videos and lyrics as the user (2026-11-24).
- STT interface streams partials and finals; local default is `parakeet-tdt-110m` (2026-11-23).
- Local TTS: `kitten-nano` (light, default) and `kokoro` v1.0 (standard), fp32 (int8 is ~2× slower on x86), lexicon frontend since sherpa-onnx 2.x has no espeak-ng (2026-11-23).
