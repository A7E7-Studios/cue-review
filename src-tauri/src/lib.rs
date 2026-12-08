pub mod agent;
pub mod capture;
pub mod cli;
pub mod cursor;
pub mod deps;
pub(crate) mod device_link;
pub mod echo;
pub mod models;
pub mod preview;
pub mod settings;
pub mod store;
pub mod stretches;
pub mod takes;
pub mod touch;
pub mod transcribe;

use models::*;
use std::{
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use store::Store;
use tauri::{Emitter, Manager};

/// A take of a session with takes, placed on the session timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TakeRef {
    index: u32,
    offset_ms: u64,
}
#[derive(Default)]
struct Runtime {
    active: Option<(Session, capture::ActiveCapture)>,
    /// Set while the active capture is a take recorded by Record more.
    active_take: Option<TakeRef>,
    processing: Option<String>,
    /// The take the processing job is working on, if it is a take job.
    processing_take: Option<TakeRef>,
    last_error: Option<String>,
    live_transcript: Option<Transcript>,
    live_cancel: Option<Arc<AtomicBool>>,
    /// The whole-take passes refining transcripts after Stop, by session id,
    /// each with its stop flag.
    refining: Vec<(String, Arc<AtomicBool>)>,
    /// Counts refined transcripts, reported as `transcriptRevision`.
    refined: u64,
}
struct AppState {
    store: Store,
    _ownership: std::fs::File,
    runtime: Mutex<Runtime>,
    installer: Mutex<()>,
    inference: Mutex<()>,
    preview: Mutex<preview::Preview>,
}
type Shared = Arc<AppState>;
type CmdState<'a> = tauri::State<'a, Shared>;
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| e.to_string())?
}

// Ownership of this guard follows the worker, so every return path releases the job.
struct ProcessingJob {
    state: Shared,
    id: String,
}
impl ProcessingJob {
    fn fail(&self, error: String) {
        if let Ok(mut runtime) = self.state.runtime.lock() {
            runtime.last_error = Some(error);
        }
    }
    /// Reports which take the job is working on in the recording status.
    fn working_on(&self, take: Option<TakeRef>) {
        if let Ok(mut runtime) = self.state.runtime.lock() {
            if runtime.processing.as_deref() == Some(self.id.as_str()) {
                runtime.processing_take = take;
            }
        }
    }
}
impl Drop for ProcessingJob {
    fn drop(&mut self) {
        if let Ok(mut runtime) = self.state.runtime.lock() {
            if runtime.processing.as_deref() == Some(self.id.as_str()) {
                runtime.processing = None;
                runtime.processing_take = None;
            }
        }
    }
}
pub fn attach_finished_video(store: &Store, session: &mut Session) -> Result<(), String> {
    let path = store.session_dir(&session.id)?.join("video.mp4");
    let output = deps::command("ffprobe")?
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=codec_type:format=duration",
            "-of",
            "json",
        ])
        .arg(&path)
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(format!(
            "The finalized recording could not be read: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let value: serde_json::Value =
        serde_json::from_slice(&output.stdout).map_err(|e| e.to_string())?;
    let duration = value["format"]["duration"]
        .as_str()
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v > 0.0)
        .ok_or("The finalized recording has no valid duration.")?;
    if value["streams"][0]["codec_type"].as_str() != Some("video") {
        return Err("The finalized recording has no video stream.".into());
    }
    session.video_path = Some(path.to_string_lossy().into());
    // In format 2, video.mp4 is only take 1's; the session lasts its takes.
    if session.videos.is_empty() {
        session.duration_ms = (duration * 1000.0).round() as u64;
    }
    Ok(())
}
fn accepts_live_update(runtime: &Runtime, id: &str, cancel: &AtomicBool) -> bool {
    !cancel.load(Ordering::Acquire)
        && runtime
            .active
            .as_ref()
            .is_some_and(|(session, _)| session.id == id)
}
fn publish_live(s: &Shared, id: &str, cancel: &AtomicBool, result: Result<Transcript, String>) {
    if let Ok(mut runtime) = s.runtime.lock() {
        if !accepts_live_update(&runtime, id, cancel) {
            return;
        }
        let previous = runtime.live_transcript.take().unwrap_or_default();
        runtime.live_transcript = Some(match result {
            Ok(live) => live,
            Err(error) => Transcript {
                status: Some("error".into()),
                error: Some(error),
                ..previous
            },
        });
    }
}
/// One live track of the take being recorded, as the live worker keeps it.
struct LiveTrack {
    track: Track,
    stretches: stretches::Stretches,
    redo: stretches::Redo,
    /// The words still being heard as last guessed, timed from the end of
    /// the last finished stretch, and how much audio lies after that end.
    guess: Transcript,
    guess_ms: u64,
}
/// The live transcript of the take's tracks as they stand, on the session
/// timeline: one track's own, or both tracks' rows merged by time.
fn live_transcript(tracks: &[LiveTrack], offset_ms: u64) -> Transcript {
    let live = |track: &LiveTrack| {
        track
            .stretches
            .live(track.guess.clone(), track.guess_ms, offset_ms)
    };
    let of = |wanted: Track| {
        tracks
            .iter()
            .find(|track| track.track == wanted)
            .map(live)
            .unwrap_or_default()
    };
    match tracks {
        [one] => live(one),
        _ => stretches::live_of_tracks(of(Track::System), of(Track::Microphone)),
    }
}
/// The live transcript covers only the capture in progress: a whole first
/// recording, or just the take being recorded, timed on the session timeline.
///
/// About every second it copies the take's live audio from the end of the last
/// finished stretch, transcribes each stretch that a pause has finished once
/// with the language's model and saves it for Stop ([`stretches`]), then
/// guesses the words after them with base. Whisper runs outside the runtime
/// lock and under the shared inference lock. Stop cancels a stretch in
/// progress, and Stop's transcription covers its audio instead.
///
/// A take recording a microphone and system audio has stretches of each
/// track. Every cycle serves the system track first, then the microphone
/// ([`stretches::turns`]), whose copy is compared with a copy of the system
/// track over the same span, so what the microphone heard from the
/// loudspeakers is silenced before it is guessed or cut into stretches
/// ([`echo`]). The live transcript holds both tracks' rows. A track that
/// cannot be copied, as a system track is until the computer first plays
/// something, is silent for that cycle and stops neither the other track
/// nor the live transcript ([`stretches::copy_for`]).
///
/// Each track is held to the language chosen in Settings. Under Auto each
/// finished stretch's language is detected until one guess is confident,
/// which holds the track from then on; the stretches before it that were made
/// in another language are transcribed again from the take's audio before
/// newer ones are handled ([`redo_provisional`]).
fn live_transcription(s: Shared, id: String, cancel: Arc<AtomicBool>, take: Option<TakeRef>) {
    if !deps::setup_status().ready {
        publish_live(&s,&id,&cancel,Err("Install local transcription tools to see words while recording. The recording will still be saved.".into()));
        return;
    }
    let take_folder = match s.store.session_dir(&id) {
        Ok(folder) => takes::take_dir(&folder, take.map_or(1, |take| take.index)),
        Err(_) => return,
    };
    let folder = take_folder.join("live");
    if let Err(error) = std::fs::create_dir_all(&folder) {
        publish_live(&s, &id, &cancel, Err(error.to_string()));
        return;
    }
    let root = s.store.root.clone();
    // Read once, so the whole take is recorded under one language choice.
    let chosen = settings::chosen_language(&settings::load(&root));
    // Chosen once, so every stretch in a language comes from the same model.
    let models = deps::TakeModels::now();
    let offset = take.map_or(0, |take| take.offset_ms);
    let snapshot = folder.join("snapshot.wav");
    let system_snapshot = folder.join("system-snapshot.wav");
    stretches::forget(&take_folder);
    let recorded = match s.runtime.lock() {
        Ok(runtime) if accepts_live_update(&runtime, &id, &cancel) => {
            runtime.active.as_ref().unwrap().1.audio_tracks()
        }
        _ => return,
    };
    let two = recorded.len() > 1;
    // In the order they are served.
    let mut tracks: Vec<LiveTrack> = stretches::turns(&recorded, 0)
        .into_iter()
        .map(|turn| LiveTrack {
            track: turn.track,
            stretches: if two {
                stretches::Stretches::of_track(turn.track, chosen)
            } else {
                stretches::Stretches::new(turn.track.file(), chosen)
            },
            redo: stretches::Redo::default(),
            guess: Transcript::default(),
            guess_ms: 0,
        })
        .collect();
    if tracks.is_empty() {
        let error = "No live microphone or desktop audio track is available";
        publish_live(&s, &id, &cancel, Err(error.into()));
        return;
    }
    let mut next = Instant::now() + stretches::LIVE_CYCLE;
    let mut cycle = 0;
    loop {
        while Instant::now() < next {
            if cancel.load(Ordering::Acquire) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        next = Instant::now() + stretches::LIVE_CYCLE;
        let mut turned = Vec::new();
        for (at, turn) in stretches::turns(&recorded, cycle).into_iter().enumerate() {
            let from = tracks[at].stretches.until_ms;
            // Copying is bounded to 60 s. Never hold runtime during inference.
            let copied = {
                let runtime = match s.runtime.lock() {
                    Ok(runtime) => runtime,
                    Err(_) => return,
                };
                if !accepts_live_update(&runtime, &id, &cancel) {
                    return;
                }
                let active = &runtime.active.as_ref().unwrap().1;
                // The microphone's echo is recognised by the system audio
                // of the same span, copied beside it.
                stretches::copy_for(turn, two, &mut |track, reference| {
                    let target = if reference {
                        &system_snapshot
                    } else {
                        &snapshot
                    };
                    active.snapshot_audio_from(track, from, target)
                })
            };
            let copied = match copied {
                stretches::Copied::Audio {
                    length_ms,
                    reference,
                } => Ok((length_ms, reference)),
                // A track of two without audio to copy is silent for this
                // cycle; the other one is served as usual.
                stretches::Copied::Silent(why) => {
                    turned.push(stretches::Turned::Silent(why));
                    continue;
                }
                stretches::Copied::Failed(error) => Err(error),
            };
            let result = copied.and_then(|(length, echo)| {
                {
                    let _inference = lock_inference(&s)?;
                    if cancel.load(Ordering::Acquire) {
                        return Err("Live transcription cancelled.".into());
                    }
                    // The guess shows at once; finishing stretches takes longer.
                    let language = tracks[at].stretches.language.clone();
                    let (guess, audio) = transcribe::live_guess(
                        &root,
                        &folder,
                        &snapshot,
                        length,
                        language.as_deref(),
                        echo.then_some(system_snapshot.as_path()),
                        turn.guess,
                        &cancel,
                    )?;
                    // Without a new guess the last one stays.
                    let guess = guess.unwrap_or_else(|| tracks[at].guess.clone());
                    tracks[at].guess = guess.clone();
                    tracks[at].guess_ms = length;
                    publish_live(&s, &id, &cancel, Ok(live_transcript(&tracks, offset)));
                    if let Some(audio) = audio {
                        let (guess, guess_ms) = transcribe::live_commit(
                            &root,
                            &take_folder,
                            &folder,
                            &models,
                            &mut tracks[at].stretches,
                            &audio,
                            guess,
                            &cancel,
                        )?;
                        tracks[at].guess = guess;
                        tracks[at].guess_ms = guess_ms;
                    }
                }
                if tracks[at].redo.pending(&tracks[at].stretches) {
                    // The track is decided: show that, then catch up.
                    publish_live(&s, &id, &cancel, Ok(live_transcript(&tracks, offset)));
                    let LiveTrack {
                        stretches, redo, ..
                    } = &mut tracks[at];
                    let redone = redo_provisional(
                        &s,
                        &id,
                        &cancel,
                        &take_folder,
                        &folder,
                        &models,
                        stretches,
                        redo,
                    );
                    if cancel.load(Ordering::Acquire) {
                        return Err("Live transcription cancelled.".into());
                    }
                    match redone {
                        stretches::Redone::Done => (),
                        // The words stay as first heard meanwhile.
                        stretches::Redone::Later(error) => {
                            eprintln!("A stretch of {id} is transcribed again later: {error}")
                        }
                        stretches::Redone::LeftToStop(error) => {
                            eprintln!(
                                "A stretch of {id} is left for Stop to transcribe again: {error}"
                            )
                        }
                    }
                }
                Ok(())
            });
            turned.push(match result {
                Ok(()) => stretches::Turned::Served,
                Err(error) => stretches::Turned::Failed(error),
            });
            if cancel.load(Ordering::Acquire) {
                return;
            }
        }
        let shown = match stretches::cycle_error(&turned) {
            Some(error) => Err(error),
            None => Ok(live_transcript(&tracks, offset)),
        };
        publish_live(&s, &id, &cancel, shown);
        if cancel.load(Ordering::Acquire) {
            return;
        }
        cycle += 1;
    }
}
/// Transcribes again, in the language the track was just held to, the
/// stretches made before that in another language, each from a fresh copy of
/// the take's live audio ([`transcribe::redo_provisional`]). A copy that
/// cannot be made is tried again at the next update; a stretch whose
/// transcription fails stays marked, for Stop.
#[allow(clippy::too_many_arguments)]
fn redo_provisional(
    s: &Shared,
    id: &str,
    cancel: &AtomicBool,
    take_folder: &std::path::Path,
    folder: &std::path::Path,
    models: &deps::TakeModels,
    stretches: &mut stretches::Stretches,
    redo: &mut stretches::Redo,
) -> stretches::Redone {
    let Ok(_inference) = lock_inference(s) else {
        return stretches::Redone::Later("The speech runtime is unavailable.".into());
    };
    transcribe::redo_provisional(
        &s.store.root,
        take_folder,
        folder,
        models,
        stretches,
        redo,
        cancel,
        // As for a snapshot: the copy is made under the runtime lock.
        &mut |track, from_ms, target| {
            let runtime = s.runtime.lock().map_err(|e| e.to_string())?;
            if !accepts_live_update(&runtime, id, cancel) {
                return Err("Live transcription cancelled.".into());
            }
            let (_, active) = runtime.active.as_ref().ok_or("No recording is active.")?;
            active.snapshot_audio_from(track, from_ms, target)
        },
    )
}
#[tauri::command]
fn list_projects(s: CmdState<'_>) -> Result<Vec<Project>, String> {
    let _runtime = s.runtime.lock().map_err(|e| e.to_string())?;
    s.store.projects()
}
#[tauri::command]
fn create_project(s: CmdState<'_>, name: String) -> Result<Project, String> {
    let _runtime = s.runtime.lock().map_err(|e| e.to_string())?;
    s.store.create_project(&name)
}
#[tauri::command]
fn rename_project(s: CmdState<'_>, id: String, name: String) -> Result<Project, String> {
    let _runtime = s.runtime.lock().map_err(|e| e.to_string())?;
    s.store.rename_project(&id, &name)
}
#[tauri::command]
fn reorder_projects(s: CmdState<'_>, ids: Vec<String>) -> Result<(), String> {
    let _runtime = s.runtime.lock().map_err(|e| e.to_string())?;
    s.store.reorder_projects(&ids)
}
fn ensure_session_not_in_use(runtime: &Runtime, id: &str) -> Result<(), String> {
    if runtime.processing.as_deref() == Some(id)
        || runtime
            .active
            .as_ref()
            .is_some_and(|(session, _)| session.id == id)
    {
        return Err("Finish recording and processing before changing this recording.".into());
    }
    Ok(())
}
fn delete_section_from_store(s: &Shared, id: &str) -> Result<(), String> {
    // Keep start/retry and other library mutations from racing the metadata updates.
    let runtime = s.runtime.lock().map_err(|e| e.to_string())?;
    for session in s.store.sessions(Some(id))? {
        ensure_session_not_in_use(&runtime, &session.id)?;
    }
    s.store.delete_project(id)
}
fn delete_session_from_store(s: &Shared, id: &str) -> Result<(), String> {
    let refining = {
        let mut runtime = s.runtime.lock().map_err(|e| e.to_string())?;
        ensure_session_not_in_use(&runtime, id)?;
        stop_refining(&mut runtime, Some(id))
    };
    // A refinement of it holds the inference lock until its Whisper is gone.
    let _inference = if refining {
        Some(lock_inference(s)?)
    } else {
        None
    };
    let runtime = s.runtime.lock().map_err(|e| e.to_string())?;
    ensure_session_not_in_use(&runtime, id)?;
    s.store.delete_session(id)
}
#[tauri::command]
async fn delete_project(s: CmdState<'_>, id: String) -> Result<(), String> {
    let s = s.inner().clone();
    blocking(move || delete_section_from_store(&s, &id)).await
}
#[tauri::command]
async fn delete_session(s: CmdState<'_>, id: String) -> Result<(), String> {
    let s = s.inner().clone();
    blocking(move || delete_session_from_store(&s, &id)).await
}
#[tauri::command]
fn list_sessions(s: CmdState<'_>, project_id: Option<String>) -> Result<Vec<Session>, String> {
    let _runtime = s.runtime.lock().map_err(|e| e.to_string())?;
    s.store.sessions(project_id.as_deref())
}
#[tauri::command]
fn rename_session(s: CmdState<'_>, id: String, name: String) -> Result<Session, String> {
    let runtime = s.runtime.lock().map_err(|e| e.to_string())?;
    ensure_session_not_in_use(&runtime, &id)?;
    s.store.rename_session(&id, &name)
}
#[tauri::command]
fn move_session(
    s: CmdState<'_>,
    id: String,
    project_id: Option<String>,
) -> Result<Session, String> {
    let runtime = s.runtime.lock().map_err(|e| e.to_string())?;
    ensure_session_not_in_use(&runtime, &id)?;
    s.store.move_session(&id, project_id.as_deref())
}
#[tauri::command]
fn get_session(s: CmdState<'_>, id: String) -> Result<Session, String> {
    s.store.session(&id)
}
#[tauri::command]
fn get_transcript(s: CmdState<'_>, id: String) -> Result<Transcript, String> {
    s.store.transcript(&id)
}
#[tauri::command]
fn get_markers(s: CmdState<'_>, id: String) -> Result<Vec<Marker>, String> {
    s.store.markers(&id)
}
#[tauri::command]
fn add_marker(s: CmdState<'_>, id: String, time_ms: u64, label: String) -> Result<Marker, String> {
    s.store.add_marker(&id, time_ms, &label)
}
#[tauri::command]
async fn list_sources() -> Result<Vec<CaptureSource>, String> {
    blocking(capture::sources).await
}
#[tauri::command]
async fn list_microphones() -> Result<Vec<Microphone>, String> {
    blocking(capture::microphones).await
}
#[tauri::command]
async fn start_preview(
    s: CmdState<'_>,
    id: String,
    source_id: String,
    errors: tauri::ipc::Channel<String>,
    drops: tauri::ipc::Channel<String>,
) -> Result<preview::StreamInfo, String> {
    let s = s.inner().clone();
    blocking(move || {
        // The runtime lock precedes preview everywhere both are needed. Keep it
        // through startup so preview cannot reopen an exclusive source mid-start.
        let runtime = s.runtime.lock().map_err(|e| e.to_string())?;
        if preview::requires_exclusive_capture(&source_id)
            && runtime.active.as_ref().is_some_and(|(session, _)| session.source_id == source_id)
        {
            return Err("Preview is paused while the selected source is recording. Stop recording before previewing it again.".into());
        }
        s.preview.lock().map_err(|e| e.to_string())?.start(
            id,
            &source_id,
            Arc::new(move |error| {
                let _ = errors.send(error);
            }),
            // The `view` label of a viewer connection that ended; the frontend
            // reconnects that image to the same stream.
            Arc::new(move |view| {
                let _ = drops.send(view);
            }),
        )
    })
    .await
}
#[tauri::command]
async fn stop_preview(s: CmdState<'_>, id: String) -> Result<(), String> {
    let s = s.inner().clone();
    blocking(move || {
        s.preview.lock().map_err(|e| e.to_string())?.stop(&id);
        Ok(())
    })
    .await
}
#[tauri::command]
async fn get_setup_status() -> Result<SetupStatus, String> {
    blocking(|| Ok(deps::setup_status())).await
}
#[tauri::command]
async fn install_transcription(s: CmdState<'_>) -> Result<SetupStatus, String> {
    let s = s.inner().clone();
    blocking(move || {
        let _guard = s.installer.lock().map_err(|e| e.to_string())?;
        let status = deps::install_transcription()?;
        deps::start_language_models_download()?;
        // Base is there now to time the devices with.
        spawn_measure(&s, false);
        Ok(status)
    })
    .await
}
/// Where transcription runs, for the light poll while the devices are
/// measured.
#[tauri::command]
async fn get_speech_device() -> Result<SpeechDevice, String> {
    blocking(|| Ok(deps::speech_device_status())).await
}
/// "Test the graphics card again": measures the devices again in the
/// background and returns where transcription runs, now measuring. Refused
/// without the graphics-card build of the runtime, and while a recording
/// runs.
#[tauri::command]
async fn test_speech_devices(s: CmdState<'_>) -> Result<SpeechDevice, String> {
    let s = s.inner().clone();
    blocking(move || {
        if deps::card_build().is_none() {
            return Err(
                "This computer's speech runtime has no graphics-card build to test.".into(),
            );
        }
        if s.runtime
            .lock()
            .map_err(|e| e.to_string())?
            .active
            .is_some()
        {
            return Err(
                "The graphics card can be tested again once the recording has stopped.".into(),
            );
        }
        spawn_measure(&s, true);
        Ok(deps::speech_device_status())
    })
    .await
}
/// Takes the inference lock for Whisper work: a recording's live
/// transcription, the pass after Stop, Retry, the refinement, a delete that
/// waits for one. A measurement of the devices that holds the lock or waits
/// for it is stopped first ([`deps::cancel_measuring`]), so no transcription
/// waits for one; it runs again at the next idle moment. The measurement
/// itself takes the lock without this.
fn lock_inference(s: &AppState) -> Result<std::sync::MutexGuard<'_, ()>, String> {
    lock_after(&s.inference, deps::cancel_measuring)
}
/// Locks `inference` once `stop_measuring` has stopped a measurement.
fn lock_after(
    inference: &Mutex<()>,
    stop_measuring: impl FnOnce(),
) -> Result<std::sync::MutexGuard<'_, ()>, String> {
    stop_measuring();
    inference.lock().map_err(|e| e.to_string())
}
/// Measures the devices on a thread of its own when that is due or `asked`
/// ([`deps::claim_measuring`]): under the inference lock, so no
/// transcription runs meanwhile, and only while nothing records. A recording
/// that starts, or a transcription that wants the lock ([`lock_inference`]),
/// cuts it short ([`deps::cancel_measuring`]), and it runs again at the next
/// idle moment, when the pass that refines a transcript after Stop has
/// ended.
fn spawn_measure(s: &Shared, asked: bool) {
    // While a recording runs nothing is claimed, so its stretches keep
    // their device.
    if s.runtime
        .lock()
        .map_or(true, |runtime| runtime.active.is_some())
    {
        return;
    }
    let Some(cancel) = deps::claim_measuring(asked) else {
        return;
    };
    let state = s.clone();
    let spawned = std::thread::Builder::new()
        .name("measure-devices".into())
        .spawn(move || {
            let Ok(_inference) = state.inference.lock() else {
                deps::give_up_measuring();
                return;
            };
            let recording = state
                .runtime
                .lock()
                .map_or(true, |runtime| runtime.active.is_some());
            if recording || cancel.load(Ordering::Acquire) {
                deps::give_up_measuring();
                return;
            }
            deps::measure_devices(&cancel);
        });
    if spawned.is_err() {
        deps::give_up_measuring();
    }
}
/// Starts or restarts downloading whichever models the chosen language needs
/// and are missing, for example after a download failed.
#[tauri::command]
fn download_language_models() -> Result<(), String> {
    deps::start_language_models_download()
}
/// The models the chosen language needs and their download, without probing
/// the tools.
#[tauri::command]
fn get_language_models() -> Vec<LanguageModel> {
    deps::language_models_status()
}
/// Every language the speech model knows, for the list in Settings.
#[tauri::command]
fn get_languages() -> Vec<Language> {
    settings::languages()
}
#[tauri::command]
fn get_agent_handoff(s: CmdState<'_>, app: tauri::AppHandle, id: String) -> Result<String, String> {
    let name = if cfg!(windows) { "cue.exe" } else { "cue" };
    let bundled = app
        .path()
        .resource_dir()
        .map_err(|e| e.to_string())?
        .join(name);
    let sibling = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .with_file_name(name);
    agent::handoff(
        &s.store,
        &id,
        if bundled.is_file() {
            &bundled
        } else {
            &sibling
        },
    )
}
#[tauri::command]
fn open_session_folder(s: CmdState<'_>, id: String) -> Result<(), String> {
    let folder = session_folder_for_shell(&s.store, &id)?;
    let opener = if cfg!(windows) {
        "explorer.exe"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    Command::new(opener).arg(&folder).spawn().map_err(|e| {
        format!(
            "Could not open {} in the file manager: {e}",
            folder.display()
        )
    })?;
    Ok(())
}
fn session_folder_for_shell(store: &Store, id: &str) -> Result<std::path::PathBuf, String> {
    store.session(id)?;
    // A packaged launcher can redirect LocalAppData for its child processes.
    // Explorer is outside that context, so give it the physical filesystem path
    // in a shell-compatible form rather than the virtualized logical path.
    let folder = store.session_dir(id)?;
    dunce::canonicalize(&folder).map_err(|e| {
        format!(
            "The recording folder {} is unavailable: {e}",
            folder.display()
        )
    })
}
/// Installs a started capture as the active recording. Returns the live
/// transcription's cancel flag.
fn activate(
    runtime: &mut Runtime,
    session: &Session,
    active: capture::ActiveCapture,
    take: Option<TakeRef>,
) -> Arc<AtomicBool> {
    runtime.last_error = None;
    runtime.live_transcript = None;
    let cancel = Arc::new(AtomicBool::new(false));
    runtime.live_cancel = Some(cancel.clone());
    runtime.active = Some((session.clone(), active));
    runtime.active_take = take;
    cancel
}
/// Stops the refinements of session `only`, or every one with `None` (a
/// recording starts); the transcript from Stop stays. Returns whether one
/// was running.
fn stop_refining(runtime: &mut Runtime, only: Option<&str>) -> bool {
    let before = runtime.refining.len();
    runtime.refining.retain(|(id, cancel)| {
        let stop = only.is_none_or(|only| only == id);
        if stop {
            cancel.store(true, Ordering::Release);
        }
        !stop
    });
    runtime.refining.len() != before
}
/// Retry transcribes whole takes: it forgets the stretches saved while
/// recording and stops a refinement of the recording.
fn forget_stretches_for_retry(s: &Shared, id: &str) -> Result<(), String> {
    stretches::forget_session(&s.store, id)?;
    if let Ok(mut runtime) = s.runtime.lock() {
        stop_refining(&mut runtime, Some(id));
    }
    Ok(())
}
/// After Stop has saved a transcript made from stretches, transcribes those
/// takes whole in the background and replaces their words, because one pass
/// over stretches makes more word errors. Waits for the inference lock, and
/// gives up when a recording is running or starts, or Retry or a delete
/// stops it.
fn spawn_refine(s: &Shared, id: &str) {
    let cancel = Arc::new(AtomicBool::new(false));
    match s.runtime.lock() {
        Ok(mut runtime) => {
            stop_refining(&mut runtime, Some(id));
            runtime.refining.push((id.to_owned(), cancel.clone()));
        }
        Err(_) => return,
    }
    let state = s.clone();
    let id = id.to_owned();
    let _ = std::thread::Builder::new()
        .name("refine-transcript".into())
        .spawn(move || {
            let outcome = lock_inference(&state).ok().and_then(|_inference| {
                let recording = state
                    .runtime
                    .lock()
                    .map_or(true, |runtime| runtime.active.is_some());
                (!recording && !cancel.load(Ordering::Acquire))
                    .then(|| transcribe::refine(&state.store, &id, &cancel))
            });
            if let Ok(mut runtime) = state.runtime.lock() {
                runtime
                    .refining
                    .retain(|(_, flag)| !Arc::ptr_eq(flag, &cancel));
                if matches!(outcome, Some(Ok(true))) {
                    runtime.refined += 1;
                }
            }
            if let Some(Err(error)) = outcome {
                eprintln!("The transcript of {id} was not refined: {error}");
            }
            // An idle moment: a measurement a recording cut short runs now.
            spawn_measure(&state, false);
        });
}
fn spawn_live(s: &Shared, id: &str, cancel: Arc<AtomicBool>, take: Option<TakeRef>) {
    let state = s.clone();
    let id = id.to_owned();
    if let Err(error) = std::thread::Builder::new()
        .name("live-transcription".into())
        .spawn(move || live_transcription(state, id, cancel, take))
    {
        if let Ok(mut runtime) = s.runtime.lock() {
            runtime.live_transcript = Some(Transcript {
                status: Some("error".into()),
                error: Some(format!("Live transcript could not start: {error}")),
                ..Default::default()
            });
        }
    }
}
#[tauri::command]
async fn start_recording(
    s: CmdState<'_>,
    project_id: Option<String>,
    name: Option<String>,
    source_id: String,
    microphone_id: Option<String>,
    system_audio: bool,
    muted: Option<bool>,
) -> Result<Session, String> {
    let s = s.inner().clone();
    blocking(move || {
        start_recording_with(
            &s,
            project_id,
            name,
            source_id,
            microphone_id,
            system_audio,
            muted,
            capture::start_muted,
        )
    })
    .await
}
/// [`start_recording`] with the capture started by `start`, so tests can
/// fake it.
#[allow(clippy::too_many_arguments)]
fn start_recording_with(
    s: &Shared,
    project_id: Option<String>,
    name: Option<String>,
    source_id: String,
    microphone_id: Option<String>,
    system_audio: bool,
    muted: Option<bool>,
    start: impl FnOnce(CaptureConfig, &std::path::Path, bool) -> Result<capture::ActiveCapture, String>,
) -> Result<Session, String> {
    {
        let mut runtime = s.runtime.lock().map_err(|e| e.to_string())?;
        if runtime.active.is_some() || runtime.processing.is_some() {
            return Err("Finish the current recording or processing job first.".into());
        }
        s.preview
            .lock()
            .map_err(|e| e.to_string())?
            .stop_for_recording(&source_id);
        let config = CaptureConfig {
            source_id,
            microphone_id,
            system_audio,
            fps: 30,
        };
        // What the chosen window or display is, since its id can name
        // something else after a restart.
        let identity = capture::source_identity(&config.source_id);
        let mut session =
            s.store
                .create_session(project_id.as_deref(), name.as_deref(), &config)?;
        if identity.is_some() {
            session.source_identity = identity;
            s.store.save_session(&session)?;
        }
        // Whisper beside a capture runs only with the live threads.
        stop_refining(&mut runtime, None);
        deps::cancel_measuring();
        match start(
            config,
            &s.store.session_dir(&session.id)?,
            muted.unwrap_or(false),
        ) {
            Ok(active) => {
                let cancel = activate(&mut runtime, &session, active, None);
                drop(runtime);
                if session.microphone_id.is_some()
                    || (session.system_audio && !session.source_id.starts_with("android:"))
                {
                    spawn_live(s, &session.id, cancel, None);
                }
                Ok(session)
            }
            Err(e) => {
                session.status = "error".into();
                session.error = Some(e.clone());
                s.store.save_session(&session)?;
                Err(e)
            }
        }
    }
}
fn finish_transcription(job: ProcessingJob) {
    let s = &job.state;
    let id = &job.id;
    let result = lock_inference(s).and_then(|_guard| transcribe::transcribe(&s.store, id));
    // Re-read under the session lock so a concurrent rename is kept.
    let saved = s.store.update_session(id, |session| {
        match &result {
            Ok(transcript) => {
                Store::apply_auto_title(session, transcript);
                session.status = "ready".into();
                session.error = None;
            }
            Err(e) => {
                session.status = "error".into();
                session.error = Some(e.clone());
            }
        }
        Ok(())
    });
    match saved {
        Ok(_) => {
            if let Err(error) = result {
                job.fail(error);
            }
        }
        Err(update) => job.fail(if s.store.session(id).is_err() {
            "Session metadata could not be read after transcription.".into()
        } else {
            result.err().unwrap_or(update)
        }),
    }
    spawn_refine(&job.state, &job.id);
}
/// Transcribes only one finished take, which ends ready or error. A take of
/// a session saved before takes kept their own videos, still waiting to be
/// joined, is upgraded first (see [`takes::upgrade`]).
fn run_take(s: &Shared, id: &str, index: u32) -> Result<(), String> {
    let session = s.store.session(id)?;
    let take = takes::list(&session)
        .into_iter()
        .find(|take| take.index == index)
        .ok_or_else(|| format!("Take {index} is not part of this recording."))?;
    if take.status == TakeStatus::Swapping {
        takes::upgrade(&s.store, id)?;
    }
    match takes::list(&s.store.session(id)?)
        .iter()
        .find(|take| take.index == index)
        .map(|take| take.status)
    {
        Some(status) if takes::on_timeline(status) => (),
        // Off the timeline, as recovery would leave a waiting take in neither video: nothing to do.
        Some(TakeStatus::Interrupted) => return Ok(()),
        Some(TakeStatus::Swapping) => {
            return Err(format!(
                "Take {index} still waits to be added to the recording: video.mp4 could not be read, and only it tells whether the take is already in it. Try again once video.mp4 can be read."
            ))
        }
        _ => return Err(format!("Take {index} has no usable video.")),
    }
    takes::set_status(&s.store, id, index, TakeStatus::Transcribing)?;
    let result =
        lock_inference(s).and_then(|_guard| transcribe::transcribe_take(&s.store, id, index));
    let status = if result.is_ok() {
        TakeStatus::Ready
    } else {
        TakeStatus::Error
    };
    takes::set_status(&s.store, id, index, status)?;
    result.map(|_| ())
}
/// Background job for takes: works through `indices` in order, then settles
/// the session status from every take's outcome.
fn finish_takes(job: ProcessingJob, indices: Vec<u32>) {
    let s = &job.state;
    let mut failure = None;
    for index in indices {
        let offset_ms = s
            .store
            .session(&job.id)
            .ok()
            .and_then(|session| takes::list(&session).into_iter().find(|t| t.index == index))
            .map_or(0, |take| take.offset_ms);
        job.working_on(Some(TakeRef { index, offset_ms }));
        if let Err(error) = run_take(s, &job.id, index) {
            failure.get_or_insert(error);
        }
    }
    let transcript = s.store.transcript(&job.id).ok();
    let settled = s.store.update_session(&job.id, |session| {
        if let Some(transcript) = &transcript {
            Store::apply_auto_title(session, transcript);
        }
        takes::settle(session, failure.clone());
        Ok(())
    });
    if let Some(error) = failure.or(settled.err()) {
        job.fail(error);
    }
    spawn_refine(&job.state, &job.id);
}
#[tauri::command]
async fn stop_recording(s: CmdState<'_>) -> Result<Session, String> {
    let s = s.inner().clone();
    blocking(move || {
        let (session, active, take) = {
            let mut runtime = s.runtime.lock().map_err(|e| e.to_string())?;
            let (session, active) = runtime.active.take().ok_or("No recording is active.")?;
            if let Some(cancel) = runtime.live_cancel.take() {
                cancel.store(true, Ordering::Release);
            }
            let take = runtime.active_take.take();
            runtime.processing = Some(session.id.clone());
            runtime.processing_take = take;
            (session, active, take)
        };
        let job = ProcessingJob {
            state: s.clone(),
            id: session.id.clone(),
        };
        match take {
            Some(take) => stop_take(job, active, take),
            None => stop_first(job, active),
        }
    })
    .await
}
/// A stopped take's device gaps, placed on the session timeline at `offset_ms`.
fn device_gaps(active: &capture::ActiveCapture, offset_ms: u64) -> Vec<DeviceGap> {
    active
        .device_gaps()
        .iter()
        .map(|&(start, end)| DeviceGap {
            start_ms: offset_ms + start,
            end_ms: offset_ms + end,
        })
        .collect()
}
/// Stops a first recording, exactly as before takes existed.
fn stop_first(job: ProcessingJob, mut active: capture::ActiveCapture) -> Result<Session, String> {
    let s = job.state.clone();
    let id = job.id.clone();
    let elapsed = active.elapsed_ms();
    let _ = s.store.update_session(&id, |session| {
        session.duration_ms = elapsed;
        session.status = "processing".into();
        Ok(())
    });
    let stopped = active.stop();
    let elapsed = active.elapsed_ms();
    let mut failure = None;
    let gaps = device_gaps(&active, 0);
    let saved = s.store.update_session(&id, |session| {
        session.duration_ms = elapsed;
        session.status = "processing".into();
        session.device_gaps.extend(gaps);
        // A source/device failure may still leave a completely usable final video.
        let video = attach_finished_video(&s.store, session);
        if let Err(error) = stopped.and(video) {
            session.status = "error".into();
            session.error = Some(error.clone());
            failure = Some(error);
        }
        Ok(())
    });
    let error = match (saved, failure) {
        (Ok(session), None) => {
            std::thread::Builder::new()
                .name("transcription".into())
                .spawn(move || finish_transcription(job))
                .map_err(|e| e.to_string())?;
            return Ok(session);
        }
        (Ok(_), Some(error)) => error,
        (Err(save), Some(error)) => format!("{error}; saving session metadata failed: {save}"),
        (Err(save), None) => {
            let saved = s.store.update_session(&id, |session| {
                session.status = "error".into();
                session.error = Some(save.clone());
                Ok(())
            });
            match saved {
                Ok(_) => save,
                Err(again) => format!("{save}; saving session metadata failed: {again}"),
            }
        }
    };
    job.fail(error.clone());
    Err(error)
}
/// Stops a take: finalizes its own files, probes them, places its video on
/// the timeline and leaves the transcription of only this take to a
/// background job.
fn stop_take(
    job: ProcessingJob,
    mut active: capture::ActiveCapture,
    take: TakeRef,
) -> Result<Session, String> {
    let s = job.state.clone();
    let id = job.id.clone();
    let _ = takes::mark_finalizing(&s.store, &id, take.index, active.elapsed_ms());
    let stopped = active.stop();
    let gaps = device_gaps(&active, take.offset_ms);
    match takes::finish_capture(&s.store, &id, take.index, stopped) {
        Ok(session) => {
            let session = if gaps.is_empty() {
                session
            } else {
                s.store
                    .update_session(&id, |session| {
                        session.device_gaps.extend(gaps);
                        Ok(())
                    })
                    .unwrap_or(session)
            };
            std::thread::Builder::new()
                .name("take".into())
                .spawn(move || finish_takes(job, vec![take.index]))
                .map_err(|e| e.to_string())?;
            Ok(session)
        }
        Err(error) => {
            job.fail(error.clone());
            Err(error)
        }
    }
}
#[tauri::command]
async fn retry_transcription(s: CmdState<'_>, id: String) -> Result<(), String> {
    let s = s.inner().clone();
    blocking(move || {
        let session = {
            let mut runtime = s.runtime.lock().map_err(|e| e.to_string())?;
            if runtime.active.is_some() || runtime.processing.is_some() {
                return Err("Finish the current job first.".into());
            }
            let session = s.store.session(&id)?;
            runtime.processing = Some(id.clone());
            runtime.processing_take = None;
            runtime.last_error = None;
            session
        };
        let job = ProcessingJob {
            state: s.clone(),
            id: id.clone(),
        };
        // Sessions with takes retry only their unfinished takes.
        let plan = (!session.takes.is_empty()).then(|| takes::retry_plan(&session));
        forget_stretches_for_retry(&s, &id)?;
        let prepared = s.store.update_session(&id, |session| {
            attach_finished_video(&s.store, session)?;
            session.status = "processing".into();
            session.error = None;
            Ok(())
        });
        if let Err(error) = prepared {
            job.fail(error.clone());
            return Err(error);
        }
        let worker = std::thread::Builder::new().name("transcription".into());
        match plan {
            Some(plan) => worker.spawn(move || finish_takes(job, plan)),
            None => worker.spawn(move || finish_transcription(job)),
        }
        .map_err(|e| e.to_string())?;
        Ok(())
    })
    .await
}
/// Starts take N of session `id` recording `source_id`: validates that the
/// session is ready (or in error with a usable video) and that nothing else
/// is recording or processing, and starts capture into `takes/<N>/` at the
/// end of the session timeline.
fn start_take(
    s: &Shared,
    id: &str,
    source_id: String,
    microphone_id: Option<String>,
    system_audio: bool,
    muted: bool,
) -> Result<Session, String> {
    start_take_with(
        s,
        id,
        source_id,
        microphone_id,
        system_audio,
        muted,
        capture::start_muted,
    )
}
fn start_take_with(
    s: &Shared,
    id: &str,
    source_id: String,
    microphone_id: Option<String>,
    system_audio: bool,
    muted: bool,
    start: impl FnOnce(CaptureConfig, &std::path::Path, bool) -> Result<capture::ActiveCapture, String>,
) -> Result<Session, String> {
    let mut runtime = s.runtime.lock().map_err(|e| e.to_string())?;
    if runtime.active.is_some() || runtime.processing.is_some() {
        return Err("Finish the current recording or processing job first.".into());
    }
    let mut session = s.store.session(id)?;
    takes::check_can_record_more(&session)?;
    // A format-1 session lasts as long as its video.mp4 on disk; a format-2
    // session already lists where its take videos end.
    if session.videos.is_empty() {
        attach_finished_video(&s.store, &mut session)
            .map_err(|e| format!("Record more needs a playable recording: {e}"))?;
    }
    s.preview
        .lock()
        .map_err(|e| e.to_string())?
        .stop_for_recording(&source_id);
    let started = takes::begin(
        &s.store,
        id,
        session.duration_ms,
        source_id.clone(),
        microphone_id,
        system_audio,
    )?;
    let take = TakeRef {
        index: started.take.index,
        offset_ms: started.take.offset_ms,
    };
    let config = CaptureConfig {
        source_id,
        microphone_id: started.take.microphone_id.clone(),
        system_audio,
        fps: 30,
    };
    let device = config.source_id.starts_with("android:");
    let folder = takes::take_dir(&s.store.session_dir(id)?, take.index);
    // Whisper beside a capture runs only with the live threads.
    stop_refining(&mut runtime, None);
    deps::cancel_measuring();
    match start(config, &folder, muted) {
        Ok(active) => {
            let session = started.session.clone();
            let cancel = activate(&mut runtime, &session, active, Some(take));
            drop(runtime);
            if started.take.microphone_id.is_some() || (system_audio && !device) {
                spawn_live(s, id, cancel, Some(take));
            }
            Ok(session)
        }
        Err(error) => {
            let restored = takes::abandon(&s.store, id, started);
            Err(match restored {
                Ok(()) => error,
                Err(restore) => format!("{error}; restoring the session failed: {restore}"),
            })
        }
    }
}
/// Continues a ready session as a new take recording `source_id`, any
/// display, window or device. As in `start_recording`, `None` for
/// `microphone_id` records without a microphone and `muted` defaults to
/// false. Returns the session with the new take recording.
#[tauri::command]
async fn record_more(
    s: CmdState<'_>,
    id: String,
    source_id: String,
    microphone_id: Option<String>,
    system_audio: bool,
    muted: Option<bool>,
) -> Result<Session, String> {
    let s = s.inner().clone();
    blocking(move || {
        start_take(
            &s,
            &id,
            source_id,
            microphone_id,
            system_audio,
            muted.unwrap_or(false),
        )
    })
    .await
}
#[tauri::command]
fn get_settings(s: CmdState<'_>) -> Settings {
    settings::load(&s.store.root)
}
#[tauri::command]
fn save_settings(s: CmdState<'_>, settings: Settings) -> Result<Settings, String> {
    save_settings_in(&s.store.root, &settings, || {
        // Before Install transcription the models come with it instead.
        let _ = deps::start_language_models_download();
    })
}
/// Saves the settings and calls `models_changed` when the language or the
/// model did, which changes the models to download.
fn save_settings_in(
    root: &std::path::Path,
    settings: &Settings,
    models_changed: impl FnOnce(),
) -> Result<Settings, String> {
    let models = |settings: &Settings| {
        (
            settings::chosen_language(settings),
            settings::large_chosen(settings),
        )
    };
    let before = models(&settings::load(root));
    let saved = settings::save(root, settings)?;
    if models(&saved) != before {
        models_changed();
    }
    Ok(saved)
}
#[tauri::command]
async fn set_microphone_muted(s: CmdState<'_>, muted: bool) -> Result<(), String> {
    let s = s.inner().clone();
    blocking(move || {
        let runtime = s.runtime.lock().map_err(|e| e.to_string())?;
        if let Some((_, active)) = &runtime.active {
            active.set_muted(muted);
        }
        Ok(())
    })
    .await
}
/// Flashes the app's taskbar button (on macOS, bounces its Dock icon) while
/// `on`, for a device recording whose video is lost, and stops it otherwise.
#[tauri::command]
fn request_attention(window: tauri::WebviewWindow, on: bool) -> Result<(), String> {
    window
        .request_user_attention(on.then_some(tauri::UserAttentionType::Critical))
        .map_err(|e| e.to_string())
}
#[tauri::command]
async fn get_recording_status(s: CmdState<'_>) -> Result<RecordingStatus, String> {
    let s = s.inner().clone();
    blocking(move || {
        let runtime = s.runtime.lock().map_err(|e| e.to_string())?;
        if let Some((session, active)) = &runtime.active {
            // elapsedMs stays relative to the take; takeOffsetMs places it.
            return Ok(RecordingStatus {
                state: "recording".into(),
                session_id: Some(session.id.clone()),
                elapsed_ms: active.elapsed_ms(),
                audio_level: active.take_audio_level(),
                error: active.error(),
                live_transcript: runtime.live_transcript.clone(),
                take_index: runtime.active_take.map(|take| take.index),
                take_offset_ms: runtime.active_take.map(|take| take.offset_ms),
                transcript_revision: runtime.refined,
                device: active.device_link().map(str::to_owned),
                device_lost_at_ms: active.device_lost_at_ms(),
            });
        }
        Ok(idle_status(&runtime))
    })
    .await
}
fn idle_status(runtime: &Runtime) -> RecordingStatus {
    RecordingStatus {
        state: if runtime.processing.is_some() {
            "processing"
        } else {
            "idle"
        }
        .into(),
        session_id: runtime.processing.clone(),
        elapsed_ms: 0,
        audio_level: 0.,
        error: runtime.last_error.clone(),
        live_transcript: None,
        take_index: runtime.processing_take.map(|take| take.index),
        take_offset_ms: runtime.processing_take.map(|take| take.offset_ms),
        transcript_revision: runtime.refined,
        device: None,
        device_lost_at_ms: None,
    }
}
pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            deps::set_resource_dir(app.path().resource_dir()?);
            let store = Store::open(store::data_root()).map_err(std::io::Error::other)?;
            let ownership = store.acquire_ownership().map_err(std::io::Error::other)?;
            // A recording that cannot be recovered never keeps the app from
            // starting. One that was still recording or processing is marked
            // as failed with a message the app shows, so it can be retried or
            // deleted; every skipped one is also logged here.
            match store.recover_interrupted() {
                Ok(skipped) => skipped.iter().for_each(|problem| eprintln!("{problem}")),
                Err(error) => eprintln!("Interrupted recordings were not checked: {error}"),
            }
            app.asset_protocol_scope()
                .allow_directory(store.root.join("sessions"), true)?;
            let state: Shared = Arc::new(AppState {
                store,
                _ownership: ownership,
                runtime: Mutex::new(Runtime::default()),
                installer: Mutex::new(()),
                inference: Mutex::new(()),
                preview: Mutex::new(preview::Preview::default()),
            });
            app.manage(state.clone());
            // A finished download of the larger model wakes the measurement,
            // which times it on the graphics card.
            let worker = state.clone();
            deps::set_measuring_worker(move || spawn_measure(&worker, false));
            // An installation that lacks a model its choices need fetches it now.
            let _ = deps::start_language_models_download();
            // The first start, or one after the app, the runtime or a display
            // driver changed, measures the devices in the background.
            spawn_measure(&state, false);
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                let s = window.state::<Shared>();
                let busy = match s.runtime.try_lock() {
                    Ok(runtime) => runtime.active.is_some() || runtime.processing.is_some(),
                    Err(_) => true,
                };
                if busy {
                    api.prevent_close();
                    let _ = window.emit(
                        "close-blocked",
                        "Finish recording and processing before closing CueReview.",
                    );
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            list_projects,
            create_project,
            rename_project,
            reorder_projects,
            delete_project,
            list_sessions,
            rename_session,
            move_session,
            delete_session,
            get_session,
            get_transcript,
            get_markers,
            add_marker,
            list_sources,
            list_microphones,
            start_preview,
            stop_preview,
            get_setup_status,
            install_transcription,
            download_language_models,
            get_language_models,
            get_speech_device,
            test_speech_devices,
            get_languages,
            get_agent_handoff,
            open_session_folder,
            start_recording,
            stop_recording,
            record_more,
            retry_transcription,
            set_microphone_muted,
            get_recording_status,
            request_attention,
            get_settings,
            save_settings
        ])
        .run(tauri::generate_context!())
        .expect("CueReview failed to start");
}

#[cfg(test)]
mod orchestration_tests {
    use super::*;
    #[test]
    fn a_new_recording_stops_refining_even_when_its_capture_fails() {
        let folder = tempfile::tempdir().unwrap();
        let state = state(folder.path().into());
        let refining = Arc::new(AtomicBool::new(false));
        state
            .runtime
            .lock()
            .unwrap()
            .refining
            .push(("earlier".into(), refining.clone()));
        let error = start_recording_with(
            &state,
            None,
            None,
            "fixture:1".into(),
            None,
            false,
            None,
            |_, _, _| Err("No display.".into()),
        )
        .unwrap_err();
        assert_eq!(error, "No display.");
        assert!(refining.load(Ordering::Acquire));
        assert!(state.runtime.lock().unwrap().refining.is_empty());
    }
    #[test]
    fn retry_forgets_stretches_and_refinements_stop_only_for_their_recording() {
        let folder = tempfile::tempdir().unwrap();
        let state = state(folder.path().into());
        let session = ready_with_takes(&state);
        let take = takes::take_dir(&state.store.session_dir(&session.id).unwrap(), 1);
        stretches::save(&take, &stretches::Stretches::new("mic.wav", Some("en"))).unwrap();
        let ours = Arc::new(AtomicBool::new(false));
        let other = Arc::new(AtomicBool::new(false));
        {
            let mut runtime = state.runtime.lock().unwrap();
            runtime.refining.push((session.id.clone(), ours.clone()));
            runtime.refining.push(("another".into(), other.clone()));
        }
        forget_stretches_for_retry(&state, &session.id).unwrap();
        assert!(!take.join("stretches/stretches.json").exists());
        assert!(
            ours.load(Ordering::Acquire),
            "Retry stops its own refinement"
        );
        assert!(
            !other.load(Ordering::Acquire),
            "and leaves another recording's"
        );
        // Deleting a recording stops its own refinement only.
        let deleted = ready_with_takes(&state);
        let theirs = Arc::new(AtomicBool::new(false));
        state
            .runtime
            .lock()
            .unwrap()
            .refining
            .push((deleted.id.clone(), theirs.clone()));
        delete_session_from_store(&state, &deleted.id).unwrap();
        assert!(theirs.load(Ordering::Acquire));
        assert!(!other.load(Ordering::Acquire));
        assert_eq!(state.runtime.lock().unwrap().refining.len(), 1);
    }
    #[test]
    fn a_transcription_stops_a_measurement_which_runs_again_when_idle() {
        let inference = Arc::new(Mutex::new(()));
        let measuring = Arc::new(Mutex::new(deps::Measuring::default()));
        let cancel = deps::claim_measuring_in(&measuring, false, || true).unwrap();
        // The measurement holds the inference lock and times its sample
        // until it is stopped, as a run of the sample is killed then.
        let (held, holding) = std::sync::mpsc::channel();
        let worker = {
            let (inference, measuring) = (inference.clone(), measuring.clone());
            std::thread::spawn(move || {
                let _lock = inference.lock().unwrap();
                held.send(()).unwrap();
                let began = Instant::now();
                while !cancel.load(Ordering::Acquire) {
                    assert!(began.elapsed() < Duration::from_secs(30), "never stopped");
                    std::thread::sleep(Duration::from_millis(5));
                }
                deps::finish_measuring_in(&measuring, false);
            })
        };
        holding.recv().unwrap();
        // Retry, the pass after Stop or the refinement asks for the lock: the
        // measurement gives up at once instead of keeping it to its end.
        let began = Instant::now();
        let lock = lock_after(&inference, || deps::cancel_measuring_in(&measuring)).unwrap();
        assert!(began.elapsed() < Duration::from_secs(10));
        worker.join().unwrap();
        drop(lock);
        // At the next idle moment it is still due, and runs again.
        assert!(deps::claim_measuring_in(&measuring, false, || true).is_some());
        // Without a measurement the lock is taken as before.
        let state = Mutex::new(deps::Measuring::default());
        drop(lock_after(&inference, || deps::cancel_measuring_in(&state)).unwrap());
    }
    #[test]
    fn changing_the_language_starts_its_model_download() {
        let root = tempfile::tempdir().unwrap();
        let started = std::cell::Cell::new(0);
        let german = Settings {
            language: Some("de".into()),
            ..Default::default()
        };
        save_settings_in(root.path(), &german, || started.set(started.get() + 1)).unwrap();
        assert_eq!(started.get(), 1);
        // Saving the vocabulary keeps the language: no new download.
        let vocabulary = Settings {
            vocabulary: Some("CueReview".into()),
            ..german.clone()
        };
        save_settings_in(root.path(), &vocabulary, || started.set(started.get() + 1)).unwrap();
        assert_eq!(started.get(), 1);
        // Back to Auto, which needs both models.
        save_settings_in(root.path(), &Settings::default(), || {
            started.set(started.get() + 1)
        })
        .unwrap();
        assert_eq!(started.get(), 2);
        // English is a choice of its own, not the same as never choosing.
        let english = Settings {
            language: Some("en".into()),
            ..Default::default()
        };
        save_settings_in(root.path(), &english, || started.set(started.get() + 1)).unwrap();
        assert_eq!(started.get(), 3);
        // A code the speech model does not know is Auto: a change from English.
        let unknown = Settings {
            language: Some("xx".into()),
            ..Default::default()
        };
        save_settings_in(root.path(), &unknown, || started.set(started.get() + 1)).unwrap();
        assert_eq!(started.get(), 4);
        save_settings_in(root.path(), &Settings::default(), || {
            started.set(started.get() + 1)
        })
        .unwrap();
        assert_eq!(started.get(), 4, "Auto stays Auto");
        // Choosing Large fetches it; the switch fetches nothing; Standard
        // again stops a download it has no use for.
        let large = Settings {
            model: Some("large".into()),
            ..Default::default()
        };
        save_settings_in(root.path(), &large, || started.set(started.get() + 1)).unwrap();
        assert_eq!(started.get(), 5);
        let switched_off = Settings {
            graphics_card: Some(false),
            ..large.clone()
        };
        save_settings_in(root.path(), &switched_off, || {
            started.set(started.get() + 1)
        })
        .unwrap();
        assert_eq!(started.get(), 5, "the switch downloads nothing");
        save_settings_in(root.path(), &Settings::default(), || {
            started.set(started.get() + 1)
        })
        .unwrap();
        assert_eq!(started.get(), 6);
    }
    #[test]
    fn shell_folder_resolves_the_physical_path_and_preserves_spaces() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path().join("recordings with spaces")).unwrap();
        let session = store
            .create_session(
                None,
                None,
                &CaptureConfig {
                    source_id: "monitor:1".into(),
                    microphone_id: None,
                    system_audio: false,
                    fps: 30,
                },
            )
            .unwrap();
        let folder = session_folder_for_shell(&store, &session.id).unwrap();
        assert_eq!(
            folder,
            dunce::canonicalize(store.session_dir(&session.id).unwrap()).unwrap()
        );
        assert!(folder.join("session.json").is_file());
        assert!(!folder.to_string_lossy().starts_with(r"\\?\"));
        assert!(session_folder_for_shell(&store, "../outside").is_err());
        assert!(session_folder_for_shell(&store, &uuid::Uuid::new_v4().to_string()).is_err());
    }
    fn state(root: std::path::PathBuf) -> Shared {
        let store = Store::open(root).unwrap();
        let ownership = store.acquire_ownership().unwrap();
        Arc::new(AppState {
            store,
            _ownership: ownership,
            runtime: Mutex::new(Runtime::default()),
            installer: Mutex::new(()),
            inference: Mutex::new(()),
            preview: Mutex::new(preview::Preview::default()),
        })
    }
    #[test]
    fn deletion_waits_for_runtime_ownership_even_after_metadata_is_ready() {
        let root = tempfile::tempdir().unwrap();
        let state = state(root.path().into());
        let section = state.store.create_project("Keep recordings").unwrap();
        let mut session = state
            .store
            .create_session(
                Some(&section.id),
                None,
                &CaptureConfig {
                    source_id: "monitor:1".into(),
                    microphone_id: None,
                    system_audio: false,
                    fps: 30,
                },
            )
            .unwrap();
        session.status = "ready".into();
        state.store.save_session(&session).unwrap();
        state.runtime.lock().unwrap().processing = Some(session.id.clone());
        assert!(delete_session_from_store(&state, &session.id).is_err());
        assert!(delete_section_from_store(&state, &section.id).is_err());
        assert!(state.store.session(&session.id).is_ok());
        assert!(state.store.project(&section.id).is_ok());
        state.runtime.lock().unwrap().processing = None;
        delete_section_from_store(&state, &section.id).unwrap();
        assert!(state
            .store
            .session(&session.id)
            .unwrap()
            .project_id
            .is_none());
        delete_session_from_store(&state, &session.id).unwrap();
        assert!(!state.store.session_dir(&session.id).unwrap().exists());
    }
    #[test]
    fn unreadable_session_releases_processing_job() {
        let folder = tempfile::tempdir().unwrap();
        let state = state(folder.path().into());
        let id = uuid::Uuid::new_v4().to_string();
        state.runtime.lock().unwrap().processing = Some(id.clone());
        finish_transcription(ProcessingJob {
            state: state.clone(),
            id,
        });
        let runtime = state.runtime.lock().unwrap();
        assert!(runtime.processing.is_none());
        assert!(runtime.last_error.as_ref().unwrap().contains("metadata"));
    }
    #[test]
    fn failed_job_guard_does_not_clear_another_session() {
        let folder = tempfile::tempdir().unwrap();
        let state = state(folder.path().into());
        state.runtime.lock().unwrap().processing = Some("new-job".into());
        drop(ProcessingJob {
            state: state.clone(),
            id: "old-job".into(),
        });
        assert_eq!(
            state.runtime.lock().unwrap().processing.as_deref(),
            Some("new-job")
        );
    }
    #[test]
    fn stopped_recording_discards_late_live_results() {
        let folder = tempfile::tempdir().unwrap();
        let state = state(folder.path().into());
        state.runtime.lock().unwrap().live_transcript = Some(Transcript {
            status: Some("previous".into()),
            ..Default::default()
        });
        let cancel = AtomicBool::new(false);
        publish_live(
            &state,
            "stopped-session",
            &cancel,
            Ok(Transcript::default()),
        );
        publish_live(
            &state,
            "stopped-session",
            &cancel,
            Err("stale worker failure".into()),
        );
        let runtime = state.runtime.lock().unwrap();
        let transcript = runtime.live_transcript.as_ref().unwrap();
        assert_eq!(transcript.status.as_deref(), Some("previous"));
        assert!(transcript.error.is_none());
        assert!(runtime.last_error.is_none());
    }
    fn word(text: &str, start_ms: u64, end_ms: u64) -> Word {
        Word {
            text: text.into(),
            start_ms,
            end_ms,
            seek_ms: None,
        }
    }
    #[test]
    fn take_snapshots_are_placed_on_the_session_timeline() {
        let update = Transcript {
            segments: vec![Segment {
                id: "segment-0".into(),
                start_ms: 100,
                end_ms: 500,
                text: "here".into(),
                words: vec![word("here", 100, 500)],
                track: None,
            }],
            ..Default::default()
        };
        let mut stretches = stretches::Stretches::new("mic.wav", Some("en"));
        stretches.push(update.clone(), 5000, "en", "ggml-small.en.bin", None);
        // Take 2 starts at 80 s on the session timeline.
        let live = stretches.live(update, 3000, 80_000);
        assert_eq!(live.segments.len(), 2);
        assert_eq!(live.segments[0].words[0].start_ms, 80_100);
        assert_eq!(live.segments[1].id, "live-5000");
        assert_eq!(
            (
                live.segments[1].words[0].start_ms,
                live.segments[1].words[0].end_ms
            ),
            (85_100, 85_500)
        );
    }
    #[test]
    fn the_live_transcript_shows_every_live_track() {
        let said = |text: &str| Transcript {
            segments: vec![Segment {
                id: "segment-0".into(),
                start_ms: 100,
                end_ms: 500,
                text: text.into(),
                words: vec![word(text, 100, 500)],
                track: None,
            }],
            ..Default::default()
        };
        let live = |track: Track, two: bool, heard: &str| LiveTrack {
            track,
            stretches: if two {
                stretches::Stretches::of_track(track, Some("en"))
            } else {
                stretches::Stretches::new(track.file(), Some("en"))
            },
            redo: stretches::Redo::default(),
            guess: said(heard),
            guess_ms: 3000,
        };
        let rows = |transcript: &Transcript| -> Vec<(String, Option<Track>, String, u64)> {
            transcript
                .segments
                .iter()
                .map(|row| (row.id.clone(), row.track, row.text.clone(), row.start_ms))
                .collect()
        };
        // A take recording one track: its own live transcript, without tracks.
        let one = [live(Track::System, false, "call")];
        let shown = live_transcript(&one, 80_000);
        assert_eq!(
            rows(&shown),
            [("live-0".to_owned(), None, "call".to_owned(), 80_100)]
        );
        assert!(shown.track_languages.is_none());
        // Both tracks: each has finished a stretch and still hears words.
        let mut two = [
            live(Track::System, true, "call"),
            live(Track::Microphone, true, "reviewer"),
        ];
        two[0]
            .stretches
            .push(said("asked"), 5000, "en", "ggml-small.en.bin", None);
        two[1]
            .stretches
            .push(said("answered"), 7000, "en", "ggml-small.en.bin", None);
        let shown = live_transcript(&two, 80_000);
        let row = |id: &str, track: Track, text: &str, start_ms: u64| {
            (id.to_owned(), Some(track), text.to_owned(), start_ms)
        };
        assert_eq!(
            rows(&shown),
            [
                row("stretch-system-0-0", Track::System, "asked", 80_100),
                row(
                    "stretch-microphone-0-0",
                    Track::Microphone,
                    "answered",
                    80_100
                ),
                row("live-system-5000", Track::System, "call", 85_100),
                row(
                    "live-microphone-7000",
                    Track::Microphone,
                    "reviewer",
                    87_100
                ),
            ]
        );
        let languages = shown.track_languages.unwrap();
        assert_eq!(languages.microphone.unwrap().language, "en");
        assert_eq!(languages.system.unwrap().language, "en");
        assert_eq!(shown.status.as_deref(), Some("provisional"));
    }
    #[test]
    fn processing_status_reports_the_take_until_the_job_ends() {
        let folder = tempfile::tempdir().unwrap();
        let state = state(folder.path().into());
        let take = TakeRef {
            index: 3,
            offset_ms: 134000,
        };
        {
            let mut runtime = state.runtime.lock().unwrap();
            runtime.processing = Some("take-job".into());
            runtime.processing_take = Some(take);
        }
        let status = idle_status(&state.runtime.lock().unwrap());
        assert_eq!(status.state, "processing");
        assert_eq!(status.session_id.as_deref(), Some("take-job"));
        assert_eq!(
            (status.take_index, status.take_offset_ms),
            (Some(3), Some(134000))
        );
        let other = ProcessingJob {
            state: state.clone(),
            id: "other".into(),
        };
        other.working_on(None);
        drop(other);
        assert_eq!(state.runtime.lock().unwrap().processing_take, Some(take));
        drop(ProcessingJob {
            state: state.clone(),
            id: "take-job".into(),
        });
        let status = idle_status(&state.runtime.lock().unwrap());
        assert_eq!(status.state, "idle");
        assert_eq!((status.take_index, status.take_offset_ms), (None, None));
    }
    fn ready_with_takes(state: &Shared) -> Session {
        ready_from(state, "android:R3CN90")
    }
    /// A ready single-take session recorded from `source_id`.
    fn ready_from(state: &Shared, source_id: &str) -> Session {
        let mut session = state
            .store
            .create_session(
                None,
                Some("Takes"),
                &CaptureConfig {
                    source_id: source_id.into(),
                    microphone_id: None,
                    system_audio: false,
                    fps: 30,
                },
            )
            .unwrap();
        session.status = "ready".into();
        session.duration_ms = 2000;
        state.store.save_session(&session).unwrap();
        session
    }
    #[test]
    fn record_more_is_refused_while_busy_or_without_a_playable_recording() {
        let folder = tempfile::tempdir().unwrap();
        let state = state(folder.path().into());
        let session = ready_with_takes(&state);
        state.runtime.lock().unwrap().processing = Some("other".into());
        assert!(start_take(
            &state,
            &session.id,
            "android:R3CN90".into(),
            None,
            false,
            false
        )
        .unwrap_err()
        .contains("Finish the current"));
        state.runtime.lock().unwrap().processing = None;
        // No video on disk: nothing to continue from.
        assert!(start_take(
            &state,
            &session.id,
            "android:R3CN90".into(),
            None,
            false,
            false
        )
        .unwrap_err()
        .contains("playable recording"));
        state
            .store
            .update_session(&session.id, |s| {
                s.status = "processing".into();
                Ok(())
            })
            .unwrap();
        assert!(start_take(
            &state,
            &session.id,
            "android:R3CN90".into(),
            None,
            false,
            false
        )
        .is_err());
        let unchanged = state.store.session(&session.id).unwrap();
        assert!(unchanged.takes.is_empty());
        assert!(state.runtime.lock().unwrap().active.is_none());
        assert!(!state
            .store
            .session_dir(&session.id)
            .unwrap()
            .join("takes")
            .exists());
    }
    #[test]
    fn record_more_records_the_source_it_is_given() {
        let folder = tempfile::tempdir().unwrap();
        let state = state(folder.path().into());
        let session = ready_from(&state, "monitor:1");
        let dir = state.store.session_dir(&session.id).unwrap();
        std::fs::write(dir.join("video.mp4"), b"take one").unwrap();
        // Take 1 is in format 2 already, so no video needs probing.
        state
            .store
            .update_session(&session.id, |s| {
                s.format_version = FORMAT_VERSION;
                s.videos = vec![TakeVideo {
                    take: 1,
                    start_ms: 0,
                    duration_ms: 2000,
                }];
                Ok(())
            })
            .unwrap();
        let mut asked = None;
        // A refinement running in the background stops when a take starts.
        let refining = Arc::new(AtomicBool::new(false));
        state
            .runtime
            .lock()
            .unwrap()
            .refining
            .push(("another".into(), refining.clone()));
        let error = start_take_with(
            &state,
            &session.id,
            "window:4242".into(),
            Some("mic:Headset".into()),
            true,
            false,
            |config, folder, muted| {
                asked = Some((config, folder.to_owned(), muted));
                Err("The window closed.".into())
            },
        )
        .unwrap_err();
        assert_eq!(error, "The window closed.");
        assert!(refining.load(Ordering::Acquire));
        let (config, take_folder, muted) = asked.unwrap();
        assert_eq!(config.source_id, "window:4242");
        assert_eq!(config.microphone_id.as_deref(), Some("mic:Headset"));
        assert!(config.system_audio && !muted);
        assert_eq!(take_folder, takes::take_dir(&dir, 2));
        // A take that cannot start leaves the session as it was.
        let restored = state.store.session(&session.id).unwrap();
        assert_eq!(restored.status, "ready");
        assert!(restored.takes.is_empty());
        assert!(!take_folder.exists());
        assert!(state.runtime.lock().unwrap().active.is_none());
    }
    #[test]
    fn retrying_a_take_that_still_waits_says_why() {
        let folder = tempfile::tempdir().unwrap();
        let state = state(folder.path().into());
        let mut session = ready_with_takes(&state);
        let take = |index, offset_ms, duration_ms, status| Take {
            index,
            offset_ms,
            duration_ms,
            status,
            folder: takes::folder_label(index),
            source_id: None,
            microphone_id: None,
            system_audio: false,
        };
        // Saved by an earlier CueReview, with a video.mp4 that cannot be read.
        session.status = "processing".into();
        session.takes = vec![
            take(1, 0, 2000, TakeStatus::Ready),
            take(2, 2000, 1500, TakeStatus::Swapping),
            take(3, 3500, 500, TakeStatus::Interrupted),
        ];
        state.store.save_session(&session).unwrap();
        let dir = state.store.session_dir(&session.id).unwrap();
        std::fs::write(dir.join("video.mp4"), b"not a video").unwrap();
        let error = run_take(&state, &session.id, 2).unwrap_err();
        assert!(
            error.contains("Take 2 still waits to be added")
                && error.contains("Try again once video.mp4 can be read"),
            "{error}"
        );
        let saved = state.store.session(&session.id).unwrap();
        assert_eq!(saved.takes[1].status, TakeStatus::Swapping);
        assert_eq!(saved.status, "processing");
        // A take off the timeline (as an upgrade leaves a take in neither
        // video) is never transcribed and is no failure, so the session
        // settles as recovery would.
        run_take(&state, &session.id, 3).unwrap();
        let saved = state.store.session(&session.id).unwrap();
        assert_eq!(saved.takes[2].status, TakeStatus::Interrupted);
        state
            .store
            .update_session(&session.id, |s| {
                s.takes.remove(1);
                Ok(())
            })
            .unwrap();
        state.runtime.lock().unwrap().processing = Some(session.id.clone());
        finish_takes(
            ProcessingJob {
                state: state.clone(),
                id: session.id.clone(),
            },
            vec![3],
        );
        let settled = state.store.session(&session.id).unwrap();
        assert_eq!(
            (settled.status.as_str(), settled.error.as_deref()),
            ("ready", None)
        );
    }
    #[test]
    fn retrying_a_take_transcribes_only_it_and_settles_the_session() {
        let folder = tempfile::tempdir().unwrap();
        let state = state(folder.path().into());
        let mut session = ready_with_takes(&state);
        // Video-only takes need no speech tools: each transcribes as empty.
        let take = |index, offset_ms, duration_ms, status| Take {
            index,
            offset_ms,
            duration_ms,
            status,
            folder: takes::folder_label(index),
            source_id: None,
            microphone_id: None,
            system_audio: false,
        };
        session.status = "processing".into();
        session.duration_ms = 3500;
        session.takes = vec![
            take(1, 0, 2000, TakeStatus::Ready),
            take(2, 2000, 1500, TakeStatus::Error),
        ];
        state.store.save_session(&session).unwrap();
        let kept = Segment {
            id: "segment-0".into(),
            start_ms: 100,
            end_ms: 900,
            text: "Take one".into(),
            words: vec![word("Take", 100, 400), word("one", 500, 900)],
            track: None,
        };
        state
            .store
            .save_transcript(
                &session.id,
                &Transcript {
                    segments: vec![kept.clone()],
                    status: Some("complete".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        state.runtime.lock().unwrap().processing = Some(session.id.clone());
        let plan = takes::retry_plan(&state.store.session(&session.id).unwrap());
        assert_eq!(plan, [2]);
        finish_takes(
            ProcessingJob {
                state: state.clone(),
                id: session.id.clone(),
            },
            plan,
        );
        let done = state.store.session(&session.id).unwrap();
        assert_eq!(
            (done.status.as_str(), done.error.as_deref()),
            ("ready", None)
        );
        assert_eq!(done.takes[1].status, TakeStatus::Ready);
        let transcript = state.store.transcript(&session.id).unwrap();
        assert_eq!(transcript.segments.len(), 1);
        assert_eq!(transcript.segments[0].text, kept.text);
        assert_eq!(
            transcript.takes,
            [
                TakeMark {
                    index: 1,
                    start_ms: 0,
                    ..Default::default()
                },
                TakeMark {
                    index: 2,
                    start_ms: 2000,
                    ..Default::default()
                }
            ]
        );
        let runtime = state.runtime.lock().unwrap();
        assert!(runtime.processing.is_none() && runtime.processing_take.is_none());
        assert!(runtime.last_error.is_none());
    }
    #[test]
    #[ignore = "Requires installed FFmpeg/ffprobe; creates and validates a real test video"]
    fn recovered_video_becomes_playable_metadata() {
        let folder = tempfile::tempdir().unwrap();
        let state = state(folder.path().into());
        let project = state.store.create_project("Recovery").unwrap();
        let mut session = state
            .store
            .create_session(
                Some(&project.id),
                Some("Interrupted source"),
                &CaptureConfig {
                    source_id: "monitor:1".into(),
                    microphone_id: None,
                    system_audio: false,
                    fps: 30,
                },
            )
            .unwrap();
        let video = state
            .store
            .session_dir(&session.id)
            .unwrap()
            .join("video.mp4");
        let output = deps::command("ffmpeg")
            .unwrap()
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=blue:s=64x64:r=10",
                "-t",
                "1",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
            ])
            .arg(&video)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(session.video_path.is_none());
        attach_finished_video(&state.store, &mut session).unwrap();
        assert_eq!(session.video_path.as_deref(), video.to_str());
        assert!((900..=1100).contains(&session.duration_ms));
        session.status = "error".into();
        session.video_path = None;
        state.store.save_session(&session).unwrap();
        assert!(agent::transcribe_existing(&state.store, &session.id)
            .unwrap()
            .segments
            .is_empty());
        let restored = state.store.session(&session.id).unwrap();
        assert_eq!(restored.status, "ready");
        assert_eq!(restored.video_path.as_deref(), video.to_str());
        session.status = "error".into();
        state.store.save_session(&session).unwrap();
        std::fs::write(&video, b"not a video").unwrap();
        assert!(attach_finished_video(&state.store, &mut session).is_err());
        assert!(agent::transcribe_existing(&state.store, &session.id).is_err());
        assert_eq!(state.store.session(&session.id).unwrap().status, "error");
    }
}
