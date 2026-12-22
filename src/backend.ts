import { Channel, convertFileSrc, invoke, isTauri } from '@tauri-apps/api/core';

export interface Project { id: string; name: string; createdAt: string }
export type TakeStatus = 'recording' | 'finalizing' | 'swapping' | 'transcribing' | 'ready' | 'error' | 'interrupted';
/**
 * One continuous capture inside a session. Take N lives in `takes/<N>/`; the root files are take 1. `sourceId` is the
 * source the take recorded (absent on older takes, which recorded the session's source), `microphoneId` absent when the
 * take has none. `swapping` appears only in sessions saved before takes kept their own videos.
 */
export interface Take { index: number; offsetMs: number; durationMs: number; status: TakeStatus; folder: string; sourceId?: string; microphoneId?: string; systemAudio: boolean }
/**
 * Start of a take on the combined timeline, for the "Take N · m:ss" divider, and the take's language: a speech-model
 * code, absent until it is known; `languageDetected` when Auto found it rather than a language chosen in Settings.
 */
export interface TakeMark { index: number; startMs: number; language?: string; languageDetected?: boolean; trackLanguages?: TrackLanguages }
/** Where a row was heard in a take transcribed from two tracks: the microphone, or the computer's audio. */
export type AudioTrack = 'microphone' | 'system';
/**
 * Each track's language in a take transcribed from two tracks, each decided on its own; a track is absent until its
 * language is known. `language` beside it stays the microphone track's.
 */
export type TrackLanguages = Partial<Record<AudioTrack, { language: string; languageDetected?: boolean }>>;
/** What a `window:` or `monitor:` source id named at the session's first capture (docs/ARCHITECTURE.md, Source identity). */
export type SourceIdentity =
  | { kind: 'window'; title: string; process: string; class: string; pid?: number; processCreatedMs?: number }
  | { kind: 'display'; device: string; left: number; top: number; right: number; bottom: number };
/** A take's own video on the session timeline. Take 1's is `videoPath`, take N's `<folderPath>/takes/<N>/video.mp4`. */
export interface TakeVideo { take: number; startMs: number; durationMs: number }
/** A stretch of the session timeline, in ms, with no device video: the device was lost, and the video is black there. */
export interface DeviceGap { startMs: number; endMs: number }
/**
 * `takes` is absent for sessions recorded before takes existed; `sourceIdentity` for sessions recorded before identities
 * and for other sources. `videos` (format 2) lists the take videos by start; without it the session has one video,
 * `videoPath`, from 0 for `durationMs`, the whole timeline's length. `deviceGaps` lists, on the session timeline, where an
 * Android or Quest take's device was gone (a gap that ran until Stop ends at its take's end); absent when there is none.
 */
export interface Session { id: string; projectId: string|null; name: string; createdAt: string; durationMs: number; status: 'recording' | 'processing' | 'ready' | 'error'; videoPath?: string; folderPath?: string; error?: string; sourceId?: string; sourceIdentity?: SourceIdentity; microphoneId?: string; systemAudio?: boolean; autoTitle?: boolean; takes?: Take[]; formatVersion?: number; videos?: TakeVideo[]; deviceGaps?: DeviceGap[] }
export interface Word { text: string; startMs: number; endMs: number; seekMs?: number }
/**
 * A transcript sentence. While recording, the live transcript lists the finished stretches first,
 * ordinary final words whose ids start `stretch-`, then at most one segment of words still being
 * heard, last, whose id starts `live-` (`stillHeard` in review.ts): its words may change every
 * second. While nothing is being heard there is no `live-` segment. A take recorded with two tracks holds both tracks'
 * finished rows merged by time, then at most one `live-` segment per track. `track` is present on every row of a take
 * transcribed from two tracks and absent on rows of a one-track take and of transcripts made before tracks existed.
 */
export interface Segment { id?: string; startMs: number; endMs: number; text: string; words: Word[]; track?: AudioTrack }
/**
 * `language` and `languageDetected` are those of a session of one take, which has no `takes`; with takes, each mark
 * carries its own. In the live transcript of a take being recorded, `language` is the take's, absent until it is decided.
 * `trackLanguages` does the same per track for a take transcribed from two tracks.
 */
export interface Transcript { segments: Segment[]; language?: string; languageDetected?: boolean; trackLanguages?: TrackLanguages; status?: string; error?: string; takes?: TakeMark[] }
export interface CaptureSource { id: string; name: string; kind: 'display' | 'window' | 'android' | 'quest' | 'camera'; available: boolean; detail?: string }
export interface Microphone { id: string; name: string }
export interface RecordingStatus { state: 'idle' | 'recording' | 'processing' | 'error'; sessionId?: string; elapsedMs?: number; audioLevel?: number; liveTranscript?: Transcript; error?: string; takeIndex?: number; takeOffsetMs?: number;
  /** Counts transcripts refined in the background after Stop; the open recording's transcript is read again when it changes. */
  transcriptRevision?: number;
  /**
   * The recorded device's link while an Android or Quest source records (`sourceId` starting `android:`): `reconnecting`
   * from the moment it drops off USB, or a Quest's capture delivers no frame for 5 s, until its video resumes. Absent for
   * other sources and when nothing records.
   */
  device?: DeviceLink;
  /** While `device` is `reconnecting`: when the device's last frame came, in ms on the take's clock like `elapsedMs`. */
  deviceLostAtMs?: number }
/** Whether a recording's Android or Quest device is recorded (`connected`) or lost and awaited (`reconnecting`). */
export type DeviceLink = 'connected' | 'reconnecting';
/** A language the speech model knows: its code (`en`, `de`, `nl`) and English name. */
export interface SpeechLanguage { code: string; name: string }
/**
 * A speech model the chosen language needs: `small.en` for English, the multilingual `small` for every other language.
 * Base transcribes until it is `ready`. A failed or missing one is fetched with `downloadLanguageModels`. With Large
 * chosen, `large-v3-turbo` comes first: it transcribes every language, on the graphics card only, and the small models
 * transcribe until it is ready and whenever the card is not used.
 */
export interface LanguageModel { model: 'small.en' | 'small' | 'large-v3-turbo'; state: 'ready' | 'downloading' | 'failed' | 'missing'; receivedBytes: number; totalBytes: number; error?: string }
/**
 * Where final transcription runs, from the last measurement of the devices. `measuring` while the devices are timed in
 * the background; the processor transcribes meanwhile. `kind` is where it runs now, and `name` the graphics card's name
 * as Vulkan gives it ("NVIDIA GeForce RTX 5090") when that is a graphics card.
 */
export interface SpeechDevice {
  state: 'measuring' | 'ready';
  kind: 'graphicsCard' | 'processor';
  name?: string;
  /**
   * The card that measured faster than the processor, kept while the switch is off or the card is stopped; absent when
   * no card beat the processor, there is none, or the runtime has no graphics build. `stopped` when a run on it failed
   * or turned out to use the processor: the processor transcribes until a new measurement.
   */
  card?: { name: string; stopped: boolean };
  /** The card ran the sample in two thirds of the processor's time or less, so Settings offers Large. While measuring, the previous result's. */
  largeOffered: boolean;
  /**
   * Large was tried on the card after its download and did not keep up: slower than the processor with the small
   * model, or too big beside a second track. The small models transcribe.
   */
  largeSlow: boolean;
  /**
   * Large transcribes final runs now: the backend's own decision, once it has tried Large on the card. False until
   * then, a few seconds after the download, and whenever the card is off, stopped or slow for it.
   */
  largeInUse: boolean;
  /**
   * The runtime has its graphics-card build (Windows x64), so the devices are measured and can be tested again. False on
   * macOS, Linux and a Windows runtime without it: Settings offers no test, and the line has nothing to unfold.
   */
  measurable: boolean;
}
/**
 * `languageModels`: one per model the chosen language needs, in download order (Auto: small.en then small), after the
 * large one when Large is chosen. Absent or empty when the environment names a custom model. `speechDevice`: where
 * transcription runs; Settings shows no device without it.
 */
export interface SetupStatus { ready: boolean; issues: string[]; dependencies?: {name:string;available:boolean;path?:string;detail?:string}[]; modelReady?:boolean; modelPath?:string; languageModels?: LanguageModel[]; speechDevice?: SpeechDevice }
export interface Marker { id: string; timeMs: number; label: string }
/**
 * App-wide preferences in `<data root>/settings.json`, shared with the `cue` CLI. An absent `language` is Auto: each
 * take's language is detected. `model: 'large'` chooses Large; absent is Standard. `graphicsCard: false` keeps
 * transcription on the processor; absent uses the graphics card where it is faster.
 */
export interface Settings { vocabulary?: string; language?: string; model?: 'large'; graphicsCard?: false }

async function call<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  if (!isTauri()) throw new Error('Open CueReview as a desktop app to access your recordings and capture devices. Run npm run tauri dev.');
  return invoke<T>(command, args);
}
// Preserve start/stop order when switching sources before startup has finished.
let previewQueue:Promise<unknown>=Promise.resolve();
function previewOperation<T>(operation:()=>Promise<T>):Promise<T> {
  const next=previewQueue.then(operation,operation);previewQueue=next.catch(()=>{});return next;
}
export const backend = {
  projects: () => call<Project[]>('list_projects'),
  createProject: (name: string) => call<Project>('create_project', { name }),
  renameProject: (id: string, name: string) => call<void>('rename_project', { id, name }),
  reorderProjects: (ids: string[]) => call<void>('reorder_projects', { ids }),
  deleteProject: (id: string) => call<void>('delete_project', { id }),
  deleteSession: (id: string) => call<void>('delete_session', { id }),
  sessions: (projectId?: string|null) => call<Session[]>('list_sessions', { projectId:projectId??null }),
  session: (id: string) => call<Session>('get_session', { id }),
  renameSession: (id: string, name: string) => call<void>('rename_session', { id, name }),
  moveSession: (id:string,projectId:string|null) => call<Session>('move_session',{id,projectId}),
  sources: () => call<CaptureSource[]>('list_sources'),
  microphones: () => call<Microphone[]>('list_microphones'),
  setup: () => call<SetupStatus>('get_setup_status'),
  installTranscription: () => call<void>('install_transcription'),
  /** Every language the speech model knows, in the speech model's order; Settings sorts them. */
  languages: () => call<SpeechLanguage[]>('get_languages'),
  /** The models the chosen language needs alone, as `setup().languageModels` reports them, without checking the tools: read each second while one downloads. */
  languageModels: () => call<LanguageModel[]>('get_language_models'),
  /** Starts the downloads of the models the chosen language needs in the background, or starts them again after a failure; a model reads `downloading` once it returns. Rejects with a message to show, e.g. while transcription is not installed. */
  downloadLanguageModels: () => call<void>('download_language_models'),
  /** Where transcription runs, as `setup().speechDevice` reports it, without checking the tools: read each second while it is `measuring`. */
  getSpeechDevice: () => call<SpeechDevice>('get_speech_device'),
  /** Starts measuring the devices again in the background and returns the status, now `measuring`. Rejects with a message to show while a recording runs. */
  testSpeechDevices: () => call<SpeechDevice>('test_speech_devices'),
  status: () => call<RecordingStatus>('get_recording_status'),
  /** `true` flashes the app's taskbar button until it comes to the front (on macOS, bounces its Dock icon once); `false` stops the flash. */
  attention: (on: boolean) => call<void>('request_attention', { on }),
  start: (projectId: string|null, name: string|null, sourceId: string, microphoneId: string | null, systemAudio: boolean, muted: boolean) => call<Session>('start_recording', { projectId, name, sourceId, microphoneId, systemAudio, muted }),
  stop: () => call<Session>('stop_recording'),
  /** Continue a ready session as a new take of any source, with its own video. A null microphone records without one, as in `start`. */
  recordMore: (id: string, sourceId: string, microphoneId: string | null, systemAudio: boolean, muted: boolean) => call<Session>('record_more', { id, sourceId, microphoneId, systemAudio, muted }),
  transcript: (id: string) => call<Transcript>('get_transcript', { id }),
  /**
   * Starts the live preview of `sourceId`. `onError` hears that the stream failed and stopped;
   * `onDrop` hears the `view` label (`?view=N` on the URL) of an image connection that ended
   * while the stream goes on, so that image can reconnect to the same URL.
   */
  preview: (sourceId: string, id:string, onError:(error:string)=>void, onDrop:(view:string)=>void = () => {}) => {
    const errors=new Channel<string>();errors.onmessage=onError;
    const drops=new Channel<string>();drops.onmessage=onDrop;
    return previewOperation(()=>call<{id:string;url:string}>('start_preview', { sourceId,id,errors,drops }));
  },
  stopPreview: (id:string) => previewOperation(()=>call<void>('stop_preview',{id})),
  openFolder: (id: string) => call<void>('open_session_folder', { id }),
  markers: (id: string) => call<Marker[]>('get_markers', { id }),
  addMarker: (id: string, timeMs: number, label: string) => call<Marker>('add_marker', { id, timeMs, label }),
  handoff: (id: string) => call<string>('get_agent_handoff', { id }),
  mute: (muted: boolean) => call<void>('set_microphone_muted', { muted }),
  retry: (id: string) => call<void>('retry_transcription', { id }),
  settings: () => call<Settings>('get_settings'),
  saveSettings: (settings: Settings) => call<Settings>('save_settings', { settings }),
};
export const videoUrl = (path: string) => convertFileSrc(path);
