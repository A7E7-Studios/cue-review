import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import type { FormEvent } from 'react';
import { isTauri } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { backend, videoUrl } from './backend';
import type { Project, RecordingStatus, Session, Settings, SetupStatus, SpeechDevice, SpeechLanguage, Transcript } from './backend';
import { CompactDragStrip, TitleBar } from './chrome/TitleBar';
import { platform as detectPlatform } from './chrome/windowApi';
import type { Platform } from './chrome/windowApi';
import { SettingsDialog } from './dialogs/SettingsDialog';
import { Icon } from './icons';
import { errorMessage, seekTime } from './review';
import { SearchDialog } from './search/SearchDialog';
import { Sidebar } from './Sidebar';
import { CaptureControls } from './workspace/CaptureControls';
import { captureEmptyState, MediaStage, reviewEmptyState } from './workspace/MediaStage';
import type { MediaStageViewProps } from './workspace/MediaStage';
import { PLAYBACK_SPEEDS, PlaybackBar } from './workspace/PlaybackBar';
import { RecordingDock } from './workspace/RecordingDock';
import { DeviceVideoAlarm } from './workspace/DeviceVideoAlarm';
import { deviceVideoMissingMs, SessionHeader } from './workspace/SessionHeader';
import { TranscriptPane } from './workspace/TranscriptPane';
import { NAMES } from './workspace/types';
import type { CaptureMenu, WorkspaceMode } from './workspace/types';
import { DeleteRecordingDialog, NameDialog } from './app/dialogs';
import type { NameDialogState } from './app/dialogs';
import { liveTake, recordingTranscript, releaseMedia, sessionVideos, takeInFlight, takeMarks, videoAt } from './app/media';
import { MICROPHONE_UNAVAILABLE, useCaptureDevices } from './app/useCaptureDevices';
import { useCompactWindow } from './app/useCompactWindow';
import { createDeviceLinkSounds } from './app/deviceLinkSounds';
import type { DeviceLinkSounds, ToneContext } from './app/deviceLinkSounds';
import { createDeviceVideoAlarm } from './app/deviceVideoAlarm';
import type { DeviceVideoAlarm as VideoAlarm, DeviceVideoAlarmState } from './app/deviceVideoAlarm';
import { useContextMenuGuard } from './app/useContextMenuGuard';
import { canTakeFocus, useFocusRescue } from './app/useFocusRescue';
import { usePreviewStream } from './app/usePreviewStream';
import { useShortcuts } from './app/useShortcuts';
import { useSidebarLayout, useSidebarSlide } from './app/useSidebarLayout';
import { useTheme } from './app/useTheme';

const EMPTY_TRANSCRIPT: Transcript = { segments: [] };
/** The chosen playback speed stays for every recording and the next start (playback-controls spec). */
const SPEED_KEY = 'cuereview.playbackSpeed';
function storedSpeed() {
  try {
    const value = Number(localStorage.getItem(SPEED_KEY));
    return (PLAYBACK_SPEEDS as readonly number[]).includes(value) ? value : 1;
  } catch { return 1; }
}
/** Runtime status polling: every 700 ms, backing off up to 10 s while the backend keeps failing. */
const POLL_MS = 700;
const POLL_MAX_MS = 10000;
const pollDelay = (failures: number) => Math.min(POLL_MS * 2 ** failures, POLL_MAX_MS);
/** Where a reloaded or newly opened video should stand; `fromSearch` marks a search result's line, whose load is no reload. */
type Playback = { id: string; time: number; playing: boolean; fromSearch?: boolean };
/** A seek into a take video that is still loading, applied once its metadata has loaded. */
type PendingSeek = { localMs: number; play: boolean };
const inProgress = (item: Session) => item.status === 'recording' || item.status === 'processing';
const settled = (item: Session) => item.status === 'ready' || item.status === 'error';

export interface AppProps {
  /** Window chrome and shortcut labels follow this platform; detected from the user agent when omitted. */
  platform?: Platform;
  /** Makes the audio context the device sounds and the alarm play on; a real AudioContext when omitted. */
  toneContext?: () => ToneContext;
}

export default function App({ platform: requested, toneContext }: AppProps = {}) {
  const os = requested ?? detectPlatform();
  /** The workspace's inline error. Dialogs show only `dialogError`, so a stale banner never reads as a dialog failure. */
  const [error, setError] = useState('');
  const [dialogError, setDialogError] = useState('');
  const [notice, setNotice] = useState('');
  const report = useCallback((problem: unknown) => { setError(errorMessage(problem)); }, []);
  const reportInDialog = useCallback((problem: unknown) => { setDialogError(errorMessage(problem)); }, []);
  const [theme, setTheme] = useTheme(report, os);
  useContextMenuGuard();
  const sidebar = useSidebarLayout();
  const { visible: sidebarVisible, overlay: sidebarOverlay, dismissOverlay } = sidebar;
  const { compact, toggleCompact, exitCompact } = useCompactWindow(report);
  const {
    sourceOptions, microphones, source, microphoneUnavailable, refreshDevices,
    sourceId, setSourceId, microphoneId, setMicrophoneId, systemAudio, setSystemAudio, muted, setMuted,
  } = useCaptureDevices();

  const [projects, setProjects] = useState<Project[]>([]);
  const [sessions, setSessions] = useState<Session[]>([]);
  const [session, setSession] = useState<Session | null>(null);
  const [draft, setDraft] = useState(true);
  const [transcript, setTranscript] = useState<Transcript>(EMPTY_TRANSCRIPT);
  const [status, setStatus] = useState<RecordingStatus>({ state: 'idle' });
  const [setup, setSetup] = useState<SetupStatus | null>(null);
  const [settings, setSettings] = useState<Settings | null>(null);
  /** The speech model's languages, which name the transcript's take languages and fill the Language select. */
  const [languages, setLanguages] = useState<SpeechLanguage[]>([]);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [captureMenu, setCaptureMenu] = useState<CaptureMenu | null>(null);
  const [previewRevision, setPreviewRevision] = useState(0);
  const [startingRecording, setStartingRecording] = useState(false);
  const [busy, setBusy] = useState(false);
  const [loading, setLoading] = useState(true);
  const [installing, setInstalling] = useState(false);
  const [dialog, setDialog] = useState<NameDialogState | null>(null);
  const [deletion, setDeletion] = useState<{ id: string; name: string } | null>(null);
  /** Why Record more failed, shown under the recording bar rather than in the workspace banner. */
  const [recordMoreError, setRecordMoreError] = useState('');
  const [searchOpen, setSearchOpen] = useState(false);
  /** The transcripts the search window searches, by session id. */
  const [searchTranscripts, setSearchTranscripts] = useState<ReadonlyMap<string, Transcript>>(() => new Map());
  /** The sessions as they are now, for the search window's reader, which starts once per opening. */
  const searchSessions = useRef<Session[]>([]);
  /** A search result's time, for a recording whose video may not load again (search spec). */
  const searchSeek = useRef<{ id: string; time: number; request: number } | null>(null);
  /** Each Ctrl/⌘+F asks the transcript to open its find bar. */
  const [findRequest, setFindRequest] = useState(0);
  /** Changing it remounts the <video>, for example to restore playback after a failed delete. */
  const [mediaRevision, setMediaRevision] = useState(0);
  /** Which of the session's take videos the <video> plays. */
  const [videoIndex, setVideoIndex] = useState(0);
  /** Session time: the loaded take video's start plus its own playback time. */
  const [time, setTime] = useState(0);
  const [duration, setDuration] = useState(0);
  const [playing, setPlaying] = useState(false);
  const [speed, setSpeed] = useState(storedSpeed);
  const [focusVideo, setFocusVideo] = useState(false);
  /** Whether leaving focus docks the sidebar again: only when it was docked before focus. */
  const focusRestoresSidebar = useRef(false);
  const [draftSection, setDraftSection] = useState<string | null>(null);

  const video = useRef<HTMLVideoElement>(null);
  const appRoot = useRef<HTMLDivElement>(null);
  const sheet = useRef<HTMLElement>(null);
  const deletionFocus = useRef<HTMLElement | null>(null);
  /** Set while the app itself unloads the video, so the resulting media events are not failures. */
  const releasing = useRef(false);
  const restorePlayback = useRef<Playback | null>(null);
  const pendingSeek = useRef<PendingSeek | null>(null);
  /** Whether the loaded video was playing: kept through the pause that ends it, for the next take. */
  const wasPlaying = useRef(false);
  const selection = useRef(0);
  /** The recording shown or about to be shown, set as soon as it is chosen (before React re-renders). */
  const shownId = useRef<string | null>(null);
  const actionEpoch = useRef(0);
  const runtimeState = useRef<RecordingStatus['state']>('idle');
  /** The last runtime error shown, so the poll does not bring back a dismissed one. */
  const runtimeError = useRef('');
  /** The last `transcriptRevision` seen, so a refined transcript is read again once. */
  const transcriptRevision = useRef<number | undefined>(undefined);
  /** The last poll failure shown, so a backend that keeps failing reports it once. */
  const pollError = useRef('');
  /** Whether a dialog is open, for errors that arrive from outside it. */
  const dialogOpen = useRef(false);
  /** Whether Settings is open: a language model reply that arrives after it closed is dropped. */
  const settingsShown = useRef(false);
  /** Setup reads sent, and the latest one whose reply is shown, so an older reply never replaces a newer one. */
  const setupReads = useRef({ sent: 0, shown: 0 });
  /** The same for the speech device, which full setup reads, the measuring poll and the test all bring. */
  const deviceReads = useRef({ sent: 0, shown: 0 });

  const recording = status.state === 'recording';
  /** The runtime transcribes one job at a time and refuses a new capture meanwhile, whichever recording it is. */
  const captureBlocked = status.state === 'processing';
  /** Processing of the open recording. A background job for another recording does not count. */
  const processing = session?.status === 'processing' || (captureBlocked && !!session && status.sessionId === session.id);
  const mode: WorkspaceMode = recording ? 'recording' : draft ? 'draft' : 'review';
  const locked = recording || busy;
  const previewPaused = (sourceId.startsWith('v4l2:') || sourceId.startsWith('avfoundation:')) && (recording || startingRecording);
  const { preview, previewError, onPreviewError, onPreviewTimeout } = usePreviewStream(sourceId, (draft || recording) && !previewPaused && !!source?.available, previewRevision);
  /** The video stays unloaded while a later take records or its video is finished. */
  const mediaHeld = takeInFlight(session);
  // Each take keeps its own video; one <video> plays the one the session time falls in.
  const videos = useMemo(() => session ? sessionVideos(session, videoUrl) : [], [session]);
  const shownVideo = Math.min(videoIndex, Math.max(videos.length - 1, 0));
  const videoSrc = session && !draft && !mediaHeld ? videos[shownVideo]?.url : undefined;
  /** Several take videos play as one timeline of the session's length; one video keeps its own length. */
  const timeline = videos.length > 1 && session ? session.durationMs : duration;
  /** Devices must have loaded: until then the microphone choice is unknown and a take would record without it. */
  const devicesReady = microphoneId !== undefined;
  const canRecordMore = !!session && !draft && settled(session) && !!videoSrc && devicesReady;
  useLayoutEffect(() => { dialogOpen.current = !!dialog || !!deletion || settingsOpen; settingsShown.current = settingsOpen; });
  const noAudio = !microphoneId && !systemAudio;
  const deviceAudioOnly = (source?.kind === 'android' || source?.kind === 'quest') && !microphoneId && systemAudio;

  useLayoutEffect(() => { document.documentElement.dataset.platform = os; }, [os]);

  const refreshProjects = useCallback(async () => {
    const [items, all] = await Promise.all([backend.projects(), backend.sessions()]);
    const sorted = all.sort((a, b) => Date.parse(b.createdAt) - Date.parse(a.createdAt));
    setProjects(items);
    setSessions(sorted);
    // A rename from the CLI (`cue rename`) reaches the open recording's title too.
    setSession(current => {
      const fresh = current && sorted.find(item => item.id === current.id);
      return current && fresh && fresh.name !== current.name ? { ...current, name: fresh.name, autoTitle: fresh.autoTitle } : current;
    });
  }, []);

  /** Opens a recording; resolves true once it is shown, false when superseded or failed. */
  const openSession = useCallback(async (id: string): Promise<boolean> => {
    const request = ++selection.current;
    restorePlayback.current = null; pendingSeek.current = null; setDraftSection(null); setLoading(true); setCaptureMenu(null); setError(''); setRecordMoreError(''); dismissOverlay();
    try {
      const next = await backend.session(id);
      const text = await backend.transcript(id);
      if (request !== selection.current) return false;
      shownId.current = next.id;
      setSession(next); setTranscript(text); setDraft(false); setTime(0); setVideoIndex(0); setPlaying(false); setDuration(next.durationMs);
      if (next.status === 'recording') {
        // Restore the capture's choices, including a later take's source and microphone.
        const take = next.takes?.find(item => item.status === 'recording');
        const recorded = take?.sourceId ?? next.sourceId;
        if (recorded) setSourceId(recorded);
        setMicrophoneId(take ? take.microphoneId || '' : next.microphoneId || '');
        setSystemAudio(take ? take.systemAudio : next.systemAudio || false);
      }
      return true;
    } catch (problem) { if (request === selection.current) report(problem); return false; }
    finally { if (request === selection.current) setLoading(false); }
  }, [report, dismissOverlay, setSourceId, setMicrophoneId, setSystemAudio]);

  // Read once: a failed read leaves the codes to name themselves and Settings to offer English and German.
  useEffect(() => { backend.languages().then(setLanguages, () => {}); }, []);

  useEffect(() => {
    let alive = true;
    (async () => {
      try {
        await refreshProjects();
        const [health, recordingStatus] = await Promise.all([backend.setup(), backend.status()]);
        if (!alive) return;
        setSetup(health); setStatus(recordingStatus); runtimeState.current = recordingStatus.state;
        if (recordingStatus.sessionId) await openSession(recordingStatus.sessionId);
        await refreshDevices();
      } catch (problem) { if (alive) report(problem); }
      finally { if (alive) setLoading(false); }
    })();
    return () => { alive = false; };
  }, [refreshProjects, refreshDevices, openSession, report]);

  useEffect(() => {
    if (!isTauri()) return;
    // The window refused to close: say why where the user is, in an open dialog or in the workspace.
    const subscription = listen<string>('close-blocked', event => (dialogOpen.current ? setDialogError : setError)(event.payload));
    return () => { void subscription.then(unlisten => unlisten()); };
  }, []);

  // The CLI can rename or add recordings while the app is in the background.
  useEffect(() => {
    const refresh = () => { void refreshProjects().catch(() => {}); };
    const visible = () => { if (document.visibilityState === 'visible') refresh(); };
    window.addEventListener('focus', refresh);
    document.addEventListener('visibilitychange', visible);
    return () => { window.removeEventListener('focus', refresh); document.removeEventListener('visibilitychange', visible); };
  }, [refreshProjects]);

  // Runtime status. Stop returns before a take is finished and transcribed, so the open
  // recording is re-read until it settles, and then its video and transcript reload.
  useEffect(() => {
    if (!isTauri()) return;
    let alive = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let failures = 0;
    const poll = async () => {
      const epoch = actionEpoch.current;
      const current = () => alive && epoch === actionEpoch.current;
      // A response about this recording lands only if it is still the one shown and the user has not
      // asked for another one (or a new draft) since this poll began, even before React re-renders.
      const picked = selection.current;
      const stillOpen = () => current() && picked === selection.current && !!session && shownId.current === session.id;
      try {
        const next = await backend.status();
        if (!current()) return;
        setStatus(next);
        const finished = runtimeState.current === 'processing' && next.state === 'idle';
        runtimeState.current = next.state;
        if (finished) await refreshProjects();
        if (!current()) return;
        if (next.error && next.error !== runtimeError.current) setError(next.error);
        runtimeError.current = next.error || '';
        // A transcript refined after Stop replaces the shown one.
        const revision = next.transcriptRevision ?? 0;
        const refined = transcriptRevision.current !== undefined && revision !== transcriptRevision.current;
        transcriptRevision.current = revision;
        if (refined && session && settled(session) && stillOpen()) {
          const text = await backend.transcript(session.id);
          if (stillOpen()) setTranscript(text);
        }
        if (session && inProgress(session) && next.state !== 'recording' && stillOpen()) {
          const fresh = await backend.session(session.id);
          if (!stillOpen()) return;
          if (settled(fresh)) {
            // The recording is done even if its transcript cannot be read yet: show it, then report the read.
            let text: Transcript | undefined;
            let unreadable: unknown;
            try { text = await backend.transcript(fresh.id); } catch (problem) { unreadable = problem; }
            if (!stillOpen()) return;
            setSession(fresh); setDuration(fresh.durationMs);
            if (text) setTranscript(text);
            if (unreadable !== undefined) report(unreadable);
            if (!finished) await refreshProjects();
          } else setSession(fresh);
        }
        failures = 0;
        pollError.current = '';
      } catch (problem) {
        if (!alive) return;
        failures++;
        // Report a failure once, not every poll; a dismissed one stays dismissed until it changes or recovers.
        const message = errorMessage(problem);
        if (message !== pollError.current) { pollError.current = message; setError(message); }
      } finally {
        if (alive) timer = setTimeout(() => void poll(), pollDelay(failures));
      }
    };
    timer = setTimeout(() => void poll(), POLL_MS);
    return () => { alive = false; clearTimeout(timer); };
  }, [session?.id, session?.status, refreshProjects, report]);

  // The device of an Android or Quest recording: the PC sounds when it is lost and when it is recorded again,
  // for a reviewer in a headset who does not see the dock. The status carries it only while such a source records.
  const deviceLinkSounds = useRef<DeviceLinkSounds | null>(null);
  useEffect(() => { (deviceLinkSounds.current ??= createDeviceLinkSounds(toneContext)).update(status.device); }, [status.device, toneContext]);
  useEffect(() => () => { deviceLinkSounds.current?.dispose(); deviceLinkSounds.current = null; }, []);
  // When its video stays lost, the alarm: a siren every few seconds, the taskbar button flashing and the red banner over
  // the preview, until the video is back; Dismiss silences it for this loss.
  const [videoAlarm, setVideoAlarm] = useState<DeviceVideoAlarmState>({ alarming: false, dismissed: false });
  const deviceVideoAlarm = useRef<VideoAlarm | null>(null);
  useEffect(() => {
    (deviceVideoAlarm.current ??= createDeviceVideoAlarm({ attention: on => void backend.attention(on).catch(() => {}), onChange: setVideoAlarm, createContext: toneContext }))
      .update(status.device, status.deviceLostAtMs === undefined ? 0 : (status.elapsedMs ?? 0) - status.deviceLostAtMs);
  }, [status.device, status.deviceLostAtMs, status.elapsedMs, toneContext]);
  useEffect(() => () => { deviceVideoAlarm.current?.dispose(); deviceVideoAlarm.current = null; }, []);
  // The preview's own stream ends with the device; once the device is recorded again, the preview starts again too.
  const lastDevice = useRef(status.device);
  useEffect(() => {
    if (lastDevice.current === 'reconnecting' && status.device === 'connected') setPreviewRevision(value => value + 1);
    lastDevice.current = status.device;
  }, [status.device]);

  useEffect(() => { if (!notice) return; const timer = setTimeout(() => setNotice(''), 4000); return () => clearTimeout(timer); }, [notice]);
  // Compact mode exists only while recording.
  useEffect(() => { if (compact && !recording) void exitCompact(); }, [compact, recording, exitCompact]);

  /** A new session; one started from a section heading is filed in that section when it records. */
  const prepare = useCallback((sectionId?: unknown) => {
    if (locked) return;
    setDraftSection(typeof sectionId === 'string' ? sectionId : null);
    selection.current++; shownId.current = null; restorePlayback.current = null; pendingSeek.current = null; dismissOverlay();
    setLoading(false); setDraft(true); setSession(null); setTranscript(EMPTY_TRANSCRIPT); setPlaying(false); setTime(0); setVideoIndex(0); setCaptureMenu(null); setRecordMoreError('');
  }, [locked, dismissOverlay]);
  /** Loads take video `index` and plays it from `localMs` once its metadata is in, playing on if `play`. */
  const loadVideo = useCallback((index: number, localMs: number, play: boolean) => {
    pendingSeek.current = { localMs, play };
    // A new source pauses the element without a pause event; the controls show what comes next.
    wasPlaying.current = play; setPlaying(play);
    setVideoIndex(index);
  }, []);
  /** Seeks the session timeline, loading another take's video when the time falls in it. */
  const seek = useCallback((ms: number) => {
    const next = seekTime(ms, timeline);
    setTime(next);
    const target = videoAt(videos, next);
    if (!target) return;
    const media = video.current;
    const pending = pendingSeek.current;
    // A video still loading takes the latest seek and keeps the play state the first one saw.
    if (target.index !== shownVideo || pending) loadVideo(target.index, target.localMs, pending ? pending.play : !!media && !media.paused);
    else if (media) media.currentTime = target.localMs / 1000;
  }, [timeline, videos, shownVideo, loadVideo]);
  const togglePlay = useCallback(async () => {
    const media = video.current;
    if (!media || mode !== 'review') return;
    // While another take's video loads, play or pause applies once it is in.
    const pending = pendingSeek.current;
    if (pending) { pending.play = !pending.play; wasPlaying.current = pending.play; setPlaying(pending.play); return; }
    // Play after the last take's end starts the session again from its first take.
    if (media.paused && media.ended && shownVideo > 0) { setTime(0); loadVideo(0, 0, true); return; }
    try { if (media.paused) await media.play(); else media.pause(); } catch (problem) { report(problem); }
  }, [mode, report, shownVideo, loadVideo]);
  // Focus video hides the sidebar and the transcript; leaving it docks the sidebar again if it was docked before.
  const toggleFocus = () => {
    if (focusVideo) { setFocusVideo(false); return; }
    // Focus clears the docked preference at any width, so a window that widens meanwhile shows no
    // sidebar; an overlay (a narrow window) simply closes. Leaving focus docks it again if it was.
    focusRestoresSidebar.current = sidebar.docked;
    sidebar.undock(); dismissOverlay();
    setFocusVideo(true);
  };
  /** Showing the sidebar while focused ends focus, so the transcript returns with it. */
  const toggleSidebar = () => {
    // It shows the sidebar now; leaving focus still docks it again if it was docked before focus.
    if (focusVideo && !sidebarVisible) { setFocusVideo(false); sidebar.show(); } else sidebar.toggle();
  };
  const wasFocused = useRef(false);
  useEffect(() => {
    if (wasFocused.current && !focusVideo && focusRestoresSidebar.current) sidebar.dock();
    if (!focusVideo) focusRestoresSidebar.current = false;
    wasFocused.current = focusVideo;
  }, [focusVideo, sidebar.dock]);
  // Focus belongs to review: a new recording or a recording in progress ends it.
  useEffect(() => { if (focusVideo && mode !== 'review') setFocusVideo(false); }, [focusVideo, mode]);
  const chooseSpeed = (next: number) => {
    setSpeed(next);
    try { localStorage.setItem(SPEED_KEY, String(next)); } catch { /* the speed still applies now */ }
    if (video.current) video.current.playbackRate = next;
  };

  /** Unloads the review video, remembering where playback was in case it must come back. */
  const unloadVideo = (id: string): Playback | null => {
    const media = video.current;
    if (!media) return null;
    const playback = { id, time: media.currentTime, playing: !media.paused };
    restorePlayback.current = null; releasing.current = true;
    releaseMedia(media);
    setPlaying(false);
    return playback;
  };
  const reloadVideo = (playback: Playback | null) => {
    if (playback) restorePlayback.current = playback;
    setMediaRevision(value => value + 1);
  };

  const start = async () => {
    if (busy || captureBlocked || loading || recording || !devicesReady) return;
    actionEpoch.current++; setBusy(true); setError(''); setCaptureMenu(null);
    try {
      if (!source?.available) throw new Error(source?.detail || 'Choose an available screen, window, or connected device first.');
      if (microphoneUnavailable) throw new Error(MICROPHONE_UNAVAILABLE);
      setStartingRecording(true);
      const target = draftSection && projects.some(section => section.id === draftSection) ? draftSection : null;
      const next = await backend.start(target, null, sourceId, microphoneId || null, systemAudio, muted);
      shownId.current = next.id;
      setSession(next); setDraft(false); setTranscript(EMPTY_TRANSCRIPT); runtimeState.current = 'recording';
      setStatus({ state: 'recording', sessionId: next.id, elapsedMs: 0 }); setTime(0); setVideoIndex(0); setPlaying(false);
      await refreshProjects();
    } catch (problem) { report(problem); }
    finally { setStartingRecording(false); setBusy(false); }
  };
  const stop = async () => {
    if (busy || !recording) return;
    actionEpoch.current++; setBusy(true); setError('');
    try {
      const next = await backend.stop();
      // A mute from the dock lasts for its take: the next one starts unmuted unless Mute is ticked again.
      setMuted(false);
      setSession(next); setDraft(false);
      runtimeState.current = next.status === 'processing' ? 'processing' : 'idle';
      setStatus({ state: runtimeState.current, sessionId: runtimeState.current === 'processing' ? next.id : undefined }); setDuration(next.durationMs);
      if (settled(next)) setTranscript(await backend.transcript(next.id));
      await refreshProjects();
    } catch (problem) { report(problem); }
    finally { setBusy(false); }
  };
  /**
   * Continues the open recording as a new take with its own video (decision 10), recording the
   * recording bar's source, system audio and microphone. A refusal, such as a window that has
   * closed, is shown under the bar with New recording as the other way forward.
   */
  const recordMore = async () => {
    if (!session || !canRecordMore || busy || loading || recording || processing || captureBlocked) return;
    if (!source?.available) { setRecordMoreError(source?.detail || 'Choose an available screen, window, or connected device first.'); return; }
    if (microphoneUnavailable) { setRecordMoreError(MICROPHONE_UNAVAILABLE); return; }
    actionEpoch.current++; setBusy(true); setError(''); setRecordMoreError(''); setCaptureMenu(null);
    // No file is replaced, so the video stays loaded; it pauses so its sound is not recorded with system audio.
    video.current?.pause();
    try {
      const next = await backend.recordMore(session.id, sourceId, microphoneId || null, systemAudio, muted);
      const take = next.takes?.find(item => item.status === 'recording') ?? next.takes?.at(-1);
      // The take records the live source; review comes back at the session's start.
      pendingSeek.current = null; setSession(next); setTime(0); setVideoIndex(0);
      runtimeState.current = 'recording';
      setStatus({ state: 'recording', sessionId: next.id, elapsedMs: 0, takeIndex: take?.index, takeOffsetMs: take?.offsetMs });
      await refreshProjects();
    } catch (problem) { setRecordMoreError(errorMessage(problem)); }
    finally { setBusy(false); }
  };
  const recordCommand = () => { if (recording) void stop(); else if (draft) void start(); else void recordMore(); };

  /** Search waits while recording, like the sidebar's rows. */
  const openSearch = () => { if (!locked) setSearchOpen(true); };
  searchSessions.current = sessions;
  // Each opening reads every settled recording's transcript again, four at a time, so a transcript
  // that changed (a retry, `cue transcribe`) is searched as it is now. Lines read at an earlier
  // opening stay listed until their new read arrives.
  useEffect(() => {
    if (!searchOpen) return;
    let alive = true;
    const queue = searchSessions.current.filter(settled);
    const next = async () => {
      for (let item = queue.shift(); item && alive; item = queue.shift()) {
        const read = await backend.transcript(item.id).catch(() => null);
        if (!alive || !read) continue;
        const id = item.id;
        setSearchTranscripts(current => new Map(current).set(id, read));
      }
    };
    void Promise.all([next(), next(), next(), next()]);
    return () => { alive = false; };
  }, [searchOpen]);
  /** A search result: the recording, standing paused at the line's time, or at its start. */
  const openResult = (id: string, atMs?: number) => {
    if (!draft && !loading && session?.id === id) {
      // Already open: the video does not load again, so seek it here.
      dismissOverlay();
      video.current?.pause();
      seek(atMs ?? 0);
      return;
    }
    const opening = openSession(id);
    const request = selection.current, time = (atMs ?? 0) / 1000;
    // A new source applies a line's time when it loads (a recording starts at 0 anyway); the layout
    // effect below covers the same source.
    if (atMs !== undefined) restorePlayback.current = { id, time, playing: false, fromSearch: true };
    searchSeek.current = { id, time, request };
    void opening.then(shown => {
      // A failed load drops what it would have applied; a superseded one leaves the newer choice's.
      if (shown || request !== selection.current) return;
      if (searchSeek.current?.request === request) searchSeek.current = null;
      if (restorePlayback.current?.fromSearch && restorePlayback.current.id === id) restorePlayback.current = null;
    });
  };
  // When the chosen recording commits, the video it shows is final. If it is the video already
  // there (the same source, shown while another load ran), it does not load again: seek it now.
  // Only for the latest selection, so an earlier choice never acts on a later one.
  useLayoutEffect(() => {
    const pending = searchSeek.current, media = video.current;
    if (!pending || session?.id !== pending.id) return;
    searchSeek.current = null;
    if (pending.request !== selection.current || !media || media.readyState < HTMLMediaElement.HAVE_METADATA) return;
    if (restorePlayback.current?.id === pending.id) restorePlayback.current = null;
    media.pause();
    // A session time, which may fall in another take's video.
    seek(pending.time * 1000);
  }, [session]);
  /** Ctrl/⌘+F: Find in the transcript; in focus, the transcript comes back first. */
  const openFind = () => {
    if (!focusVideo) { setFindRequest(value => value + 1); return; }
    setFocusVideo(false);
    requestAnimationFrame(() => setFindRequest(value => value + 1));
  };
  useShortcuts({
    platform: os,
    enabled: !dialog && !deletion && !settingsOpen && !searchOpen && !captureMenu,
    onRecord: recordCommand,
    onNew: prepare,
    onTogglePlay: mode === 'review' && videoSrc ? () => void togglePlay() : undefined,
    onSeekBy: mode === 'review' ? delta => seek(time + delta) : undefined,
    onSearch: locked ? undefined : openSearch,
    onFind: mode === 'review' ? openFind : undefined,
    onEscape: sidebarOverlay ? dismissOverlay : focusVideo ? () => setFocusVideo(false) : undefined,
  });

  const changeMuted = async (next: boolean) => {
    try { await backend.mute(next); setMuted(next); } catch (problem) { report(problem); }
  };
  /** Every dialog opens without an error of its own. */
  const openDialog = (next: NameDialogState) => { setDialogError(''); setDialog(next); };
  const submitDialog = async (event: FormEvent) => {
    event.preventDefault();
    if (!dialog) return;
    const name = dialog.value.trim();
    if (!name) return;
    setBusy(true); setDialogError('');
    // A new section closes the dialog before moving a recording into it; a failed move belongs to the workspace.
    let closed = false;
    try {
      if (dialog.kind === 'section') {
        const next = await backend.createProject(name);
        setDialog(null); closed = true;
        await refreshProjects();
        if (dialog.sessionId) {
          const moved = await backend.moveSession(dialog.sessionId, next.id);
          setSession(current => current?.id === moved.id ? { ...current, projectId: moved.projectId } : current);
          await refreshProjects();
        }
      }
      if (dialog.kind === 'renameSection') { await backend.renameProject(dialog.id!, name); await refreshProjects(); }
      if (dialog.kind === 'renameRecording') {
        await backend.renameSession(dialog.id!, name);
        setSession(current => current && current.id === dialog.id ? { ...current, name } : current);
        await refreshProjects();
      }
      setDialog(null);
    } catch (problem) { (closed ? report : reportInDialog)(problem); }
    finally { setBusy(false); }
  };
  const copyHandoff = async () => {
    if (!session || recording || processing || busy) return;
    setBusy(true);
    try {
      const text = await backend.handoff(session.id);
      await navigator.clipboard.writeText(text);
      setNotice('Agent instructions copied');
    } catch (problem) { report(problem); }
    finally { setBusy(false); }
  };
  const moveSession = async (id: string, sectionId: string | null): Promise<boolean> => {
    const item = sessions.find(entry => entry.id === id);
    if (!item || locked || inProgress(item)) return false;
    if (item.projectId === sectionId) return true;
    setBusy(true); setError('');
    try {
      const moved = await backend.moveSession(id, sectionId);
      setSession(current => current?.id === moved.id ? { ...current, projectId: moved.projectId } : current);
      await refreshProjects();
      return true;
    } catch (problem) { report(problem); return false; }
    finally { setBusy(false); }
  };
  const reorderSections = async (ids: string[]): Promise<boolean> => {
    if (locked) return false;
    setBusy(true); setError('');
    try { await backend.reorderProjects(ids); await refreshProjects(); return true; }
    catch (problem) { report(problem); return false; }
    finally { setBusy(false); }
  };
  const deleteSection = async (item: Project) => {
    if (locked || sessions.some(entry => entry.projectId === item.id && inProgress(entry))) return;
    setBusy(true); setError('');
    try {
      await backend.deleteProject(item.id);
      setProjects(items => items.filter(section => section.id !== item.id));
      setSessions(items => items.map(entry => entry.projectId === item.id ? { ...entry, projectId: null } : entry));
      setSession(current => current?.projectId === item.id ? { ...current, projectId: null } : current);
      await refreshProjects();
      setNotice('Section deleted. Recordings moved to Recents.');
    } catch (problem) {
      report(problem);
      await refreshProjects().catch(() => {});
      if (session) await backend.session(session.id).then(fresh => setSession(current => current?.id === fresh.id ? { ...current, projectId: fresh.projectId } : current)).catch(() => {});
    } finally { setBusy(false); }
  };
  const deleteRecording = async () => {
    if (!deletion || locked) return;
    const item = sessions.find(entry => entry.id === deletion.id);
    if (!item || inProgress(item)) return;
    setBusy(true); setDialogError(''); selection.current++; actionEpoch.current++;
    // Windows holds the playing file open. Release it before deleting the folder.
    const playback = session?.id === item.id ? unloadVideo(item.id) : null;
    let deleted = false;
    try {
      await backend.deleteSession(item.id);
      deleted = true;
      setSessions(items => items.filter(entry => entry.id !== item.id));
      setDeletion(null);
      if (session?.id === item.id) {
        shownId.current = null;
        setSession(null); setDraft(true); setTranscript(EMPTY_TRANSCRIPT); setTime(0); setVideoIndex(0); setDuration(0); setPlaying(false); setLoading(false); setFocusVideo(false);
      }
      await refreshProjects();
      setNotice('Recording deleted');
    } catch (problem) {
      if (!deleted && playback) reloadVideo(playback);
      reportInDialog(problem);
    } finally { releasing.current = false; setBusy(false); }
  };
  const retry = async () => {
    // The runtime transcribes one job at a time, whichever recording it belongs to.
    if (!session || busy || captureBlocked) return;
    setBusy(true);
    try {
      await backend.retry(session.id);
      setSession({ ...session, status: 'processing', error: undefined });
      runtimeState.current = 'processing';
      setStatus({ state: 'processing', sessionId: session.id });
      setError('');
    } catch (problem) { report(problem); }
    finally { setBusy(false); }
  };
  /** Settings may close while it works: a late failure then goes to the workspace. */
  const reportFromSettings = (problem: unknown) => (dialogOpen.current ? reportInDialog : report)(problem);
  const install = async () => {
    setInstalling(true); setDialogError('');
    try { await backend.installTranscription(); await readSetup(); setNotice('Transcription tools installed'); }
    catch (problem) { reportFromSettings(problem); }
    finally { setInstalling(false); }
  };
  /**
   * A full setup reply always shows the tools; its language models and speech device only when no later read
   * has shown them already. The light polls show only the models or the device, and only while Settings is open.
   */
  const readSetup = async () => {
    const ticket = ++setupReads.current.sent;
    const deviceTicket = ++deviceReads.current.sent;
    const value = await backend.setup();
    const stale = ticket < setupReads.current.shown;
    if (!stale) setupReads.current.shown = ticket;
    const staleDevice = deviceTicket < deviceReads.current.shown;
    if (!staleDevice) deviceReads.current.shown = deviceTicket;
    setSetup(current => current ? {
      ...value,
      ...(stale && { languageModels: current.languageModels }),
      ...(staleDevice && { speechDevice: current.speechDevice }),
    } : value);
  };
  /** Shows a speech device that the poll or the test read, unless a later read has shown one already. */
  const readDevice = async (read: () => Promise<SpeechDevice>, whileShown: boolean) => {
    const ticket = ++deviceReads.current.sent;
    const device = await read();
    if (ticket < deviceReads.current.shown || (whileShown && !settingsShown.current)) return;
    deviceReads.current.shown = ticket;
    setSetup(current => current && { ...current, speechDevice: device });
  };
  /** The light read Settings polls while the devices are measured. */
  const pollSpeechDevice = () => readDevice(backend.getSpeechDevice, true);
  /** Test the graphics card again: the reply, now measuring, starts the poll. */
  const testSpeechDevices = () => readDevice(backend.testSpeechDevices, false);
  /** Settings reads it on opening and on Check again. */
  const refreshSetup = () => void readSetup().catch(reportFromSettings);
  /** The light read Settings polls while a language model downloads. */
  const pollLanguageModels = async () => {
    const ticket = ++setupReads.current.sent;
    const models = await backend.languageModels();
    if (ticket < setupReads.current.shown || !settingsShown.current) return;
    setupReads.current.shown = ticket;
    setSetup(current => current && { ...current, languageModels: models });
  };
  const openSettings = () => {
    setDialogError(''); setSettingsOpen(true);
    backend.settings().then(setSettings).catch(reportFromSettings);
    if (!languages.length) backend.languages().then(setLanguages, () => {});
    refreshSetup();
  };
  const saveSettings = async (next: Settings) => { setSettings(await backend.saveSettings(next)); };

  // Workspace contents
  const marks = takeMarks(session, transcript);
  const shownTranscript = recording ? recordingTranscript(transcript, status) : { ...transcript, takes: marks };
  const transcriptError = mode === 'review' && !processing && (session?.status === 'error' || transcript.error)
    ? transcript.error || session?.error || 'The transcript could not be created.' : undefined;
  const emptyMessage = recording
    ? noAudio ? 'No audio input was selected for this recording.'
      : !setup?.modelReady ? 'Transcription needs setup.'
        : deviceAudioOnly ? 'Device audio is transcribed after recording.' : 'Listening… transcript updates in short batches.'
    : processing ? 'Transcribing…'
      : draft ? noAudio && microphoneId !== undefined ? 'No audio input is selected, so this recording will be video only.' : 'Words appear here while you record.'
        : loading ? undefined : 'No speech was detected in this recording.';
  const empty = mode !== 'review'
    ? captureEmptyState({ source, loading, paused: previewPaused, previewError })
    : reviewEmptyState({ loading, processing: processing || mediaHeld });
  const startMs = videos[shownVideo]?.startMs ?? 0;
  const videoProps: MediaStageViewProps['videoProps'] = {
    // While another take's video loads, the old one's time is not the session's.
    onTimeUpdate: event => { if (!pendingSeek.current) setTime(startMs + event.currentTarget.currentTime * 1000); },
    onLoadedMetadata: event => {
      const media = event.currentTarget;
      if (videos.length <= 1) setDuration(Number.isFinite(media.duration) ? media.duration * 1000 : session?.durationMs ?? 0);
      media.playbackRate = speed;
      const pending = pendingSeek.current;
      const restore = restorePlayback.current;
      if (pending) {
        pendingSeek.current = null; restorePlayback.current = null;
        media.currentTime = pending.localMs / 1000; setTime(startMs + pending.localMs);
        if (pending.play) void media.play().catch(report);
      } else if (restore && restore.id === session?.id && restore.fromSearch) {
        // A search result's line is a session time: it may fall in another take's video.
        restorePlayback.current = null;
        const target = videoAt(videos, restore.time * 1000);
        if (target && target.index !== shownVideo) { loadVideo(target.index, target.localMs, false); return; }
        media.currentTime = (target?.localMs ?? restore.time * 1000) / 1000; setTime(restore.time * 1000);
      } else if (restore && restore.id === session?.id) {
        restorePlayback.current = null;
        media.currentTime = restore.time; setTime(startMs + restore.time * 1000);
        if (restore.playing) void media.play().catch(report);
      }
    },
    onPlay: () => { wasPlaying.current = true; setPlaying(true); },
    // Reaching the end pauses first; whether it was playing still decides the next take.
    onPause: event => { if (!event.currentTarget.ended) wasPlaying.current = false; setPlaying(false); },
    // The next take's video goes on from its start, playing if this one was; the last one ends playback.
    onEnded: () => {
      if (shownVideo + 1 < videos.length) { setTime(videos[shownVideo + 1].startMs); loadVideo(shownVideo + 1, 0, wasPlaying.current); }
      else { wasPlaying.current = false; setPlaying(false); }
    },
    onClick: () => void togglePlay(),
    onError: () => {
      pendingSeek.current = null;
      // The app's own reload of a video may fail on the way; a search result's video is no reload.
      const restore = restorePlayback.current?.id === session?.id ? restorePlayback.current : null;
      if (restore) restorePlayback.current = null;
      if (!releasing.current && (!restore || restore.fromSearch)) setError('This recording could not be played. Open its folder to inspect the video file.');
    },
  };

  const alarmBanner = recording && videoAlarm.alarming && status.device === 'reconnecting' && <DeviceVideoAlarm sourceName={source?.name || 'Capture source'}
    lostAtMs={status.deviceLostAtMs} hasMicrophone={!!microphoneId && !microphoneUnavailable} muted={muted} dismissed={videoAlarm.dismissed}
    onDismiss={() => deviceVideoAlarm.current?.dismiss()}/>;
  const dock = <RecordingDock platform={os} elapsedMs={status.elapsedMs || 0} take={status.takeIndex ?? 1} audioLevel={status.audioLevel}
    sourceName={source?.name || 'Capture source'} reconnecting={status.device === 'reconnecting'} hasMicrophone={!!microphoneId && !microphoneUnavailable}
    microphoneName={microphones.find(item => item.id === microphoneId)?.name} muted={muted} onMuted={next => void changeMuted(next)}
    compact={compact} onToggleCompact={() => void toggleCompact()} stopDisabled={busy} onStop={() => void stop()}/>;
  // The recording bar in a draft and in review: its choices are the app's, and set the next recording's or take's
  // source, system audio and microphone.
  const bar = {
    platform: os, sources: sourceOptions, source, systemAudio, microphones, microphoneId, microphoneUnavailable, muted, menu: captureMenu, onMenu: setCaptureMenu,
    onSelectSource: (id: string) => { setSourceId(id); setPreviewRevision(value => value + 1); }, onSystemAudio: setSystemAudio,
    onSelectMicrophone: setMicrophoneId, onMuted: setMuted, onRefreshMicrophones: () => void refreshDevices().catch(report),
    onRefreshSources: () => void refreshDevices().then(() => setPreviewRevision(value => value + 1)).catch(report),
    locked, busy,
  };
  // `busy` is a moment, not a state of the control: those buttons stay focusable (aria-disabled), so focus never drops to the page.
  const controls = mode === 'recording' ? dock
    : mode === 'draft' ? <CaptureControls {...bar}
        recordLabel={busy ? NAMES.pleaseWait : captureBlocked ? NAMES.transcribing : NAMES.record}
        recordDisabled={captureBlocked || loading || !devicesReady || !source?.available || microphoneUnavailable} recordBusy={busy} onRecord={() => void start()}/>
      : <>
        <PlaybackBar platform={os} timeMs={time} durationMs={timeline} segments={shownTranscript.segments} takes={marks} onSeek={seek}
          playing={playing} canPlay={!!videoSrc} onTogglePlay={() => void togglePlay()} speed={speed} onSpeed={chooseSpeed}
          focused={focusVideo} onToggleFocus={toggleFocus}/>
        <CaptureControls {...bar} review
          recordLabel={NAMES.recordMore} recordDisabled={!canRecordMore || loading || processing || captureBlocked || !source?.available} recordBusy={busy} onRecord={() => void recordMore()}
          recordMoreError={recordMoreError || undefined} onNewRecording={prepare} onDismissRecordMoreError={() => setRecordMoreError('')}/>
      </>;

  // Focus that loses its control goes to the control taking its place (decisions 6 and 9).
  useFocusRescue(appRoot, lost => {
    const find = (selector: string) => [...(appRoot.current?.querySelectorAll(selector) ?? [])].find(canTakeFocus);
    const toggle = lost.classList.contains('chrome-sidebar-toggle');
    if (toggle || lost.closest('.sidebar')) {
      // A row disabled for a moment keeps its place; a hidden sidebar or toggle hands focus to its counterpart.
      if (lost.isConnected && !lost.closest('[inert]')) return null;
      return sidebarVisible ? find('.sidebar .side-collapse') ?? find('.chrome-sidebar-toggle') : find('.chrome-sidebar-toggle');
    }
    // Compact and Expand swap with the layout: focus follows to the other one.
    const label = lost.getAttribute('aria-label');
    if (label === NAMES.compact || label === NAMES.expand) {
      const other = find(`.cr-dock-button[aria-label="${label === NAMES.compact ? NAMES.expand : NAMES.compact}"]`);
      if (other) return other;
    }
    // Not to Stop: a second Enter on Dismiss would end the recording.
    if (label === NAMES.dismissAlarm) return sheet.current;
    if (mode === 'recording') return find('.cr-stop');
    return find('.cr-stage-controls .cr-record') ?? sheet.current;
  });
  const errorBanner = error && !dialog && !deletion && !settingsOpen && <div className="app-error" role="alert">
    <Icon name="warning" strokeWidth={1.8}/><p>{error}</p>
    <button type="button" aria-label={NAMES.dismissError} title={NAMES.dismissError} onClick={() => setError('')}><Icon name="close" strokeWidth={1.8}/></button>
  </div>;
  const setupBanner = setup && !setup.ready && !recording && <div className="app-setup">
    <span>Transcription needs setup.</span>
    <button type="button" onClick={openSettings}>{NAMES.reviewSetup}<Icon name="arrow" strokeWidth={1.8}/></button>
  </div>;

  const workspace = <main ref={sheet} className="app-sheet" tabIndex={-1} data-dialog-focus-fallback>
    <div className="cr-center">
      <SessionHeader title={draft ? NAMES.newRecording : session?.name || 'Recording'} draft={draft}
        renameDisabled={recording || processing || busy} onRename={() => session && openDialog({ kind: 'renameRecording', id: session.id, value: session.name })}
        onOpenFolder={() => session && void backend.openFolder(session.id).catch(report)}
        copyDisabled={recording || processing} copyBusy={busy} onCopyForAgent={() => void copyHandoff()}
        deviceVideoMissingMs={mode === 'review' ? deviceVideoMissingMs(session?.deviceGaps) : undefined}/>
      {errorBanner}
      {setupBanner}
      <MediaStage mode={mode} previewUrl={preview || undefined} sourceName={source?.name} previewError={previewError || undefined}
        onPreviewError={onPreviewError} onPreviewTimeout={onPreviewTimeout} onRetryPreview={() => setPreviewRevision(value => value + 1)}
        videoSrc={videoSrc} videoKey={`${session?.id}:${mediaRevision}`} videoRef={video} videoProps={videoProps} empty={empty}
        focused={focusVideo && mode === 'review'} alarm={alarmBanner || undefined}>
        {controls}
      </MediaStage>
    </div>
    {!(focusVideo && mode === 'review') && <div className="cr-transcript-column">
      <TranscriptPane mode={mode} transcript={shownTranscript} timeMs={recording ? (status.takeOffsetMs ?? 0) + (status.elapsedMs || 0) : time} onSeek={seek}
        status={recording ? 'recording' : processing ? 'processing' : undefined} liveTake={liveTake(status)} languages={languages}
        liveError={recording ? status.liveTranscript?.error : undefined} emptyMessage={emptyMessage}
        error={transcriptError} onRetry={() => void retry()} retryDisabled={captureBlocked} retryBusy={busy}
        findRequest={findRequest}/>
    </div>}
  </main>;

  // The sidebar slides out and in, except beside a live preview or a recording, so live video is never resized by an animation.
  const liveVideo = mode !== 'review';
  const sidebarSlide = useSidebarSlide(sidebarVisible, sidebarOverlay, liveVideo);
  const sidebarElement = sidebarSlide.present && <div className="app-sidebar-slot" data-state={sidebarSlide.phase} inert={!sidebarVisible || undefined}><Sidebar platform={os} showCollapse={os === 'macos'} utilities={null} onSearch={openSearch}
    sections={projects} sessions={sessions} activeId={draft ? undefined : session?.id} locked={locked} loading={loading}
    onCollapse={sidebar.hide} onNew={prepare} onOpen={id => void openSession(id)}
    onRename={item => openDialog({ kind: 'renameRecording', id: item.id, value: item.name })}
    onRenameSection={item => openDialog({ kind: 'renameSection', id: item.id, value: item.name })}
    onCreateSection={sessionId => openDialog({ kind: 'section', sessionId, value: '' })} onNewInSection={prepare}
    onMove={moveSession} onReorder={reorderSections} onDeleteSection={item => void deleteSection(item)}
    onDeleteSession={item => { deletionFocus.current = document.activeElement instanceof HTMLElement ? document.activeElement : null; setDialogError(''); setDeletion({ id: item.id, name: item.name }); }}/></div>;
  const titleBar = <TitleBar platform={os} sidebarVisible={sidebarVisible} onToggleSidebar={toggleSidebar}
    onOpenSettings={openSettings}/>;

  return <div ref={appRoot} className="app" data-platform={os} data-sidebar={compact ? undefined : !sidebarSlide.present ? 'hidden' : sidebarSlide.overlay ? 'overlay' : 'docked'}
    data-sidebar-motion={liveVideo ? 'instant' : 'slide'} data-compact={compact || undefined}>
    {compact ? <>
      <CompactDragStrip platform={os}/>
      <main ref={sheet} className="app-compact" tabIndex={-1} data-dialog-focus-fallback>{errorBanner}{alarmBanner}{dock}</main>
    </> : os === 'macos' ? <div className="app-body">
      {sidebarElement}
      <div className="app-main">{titleBar}{workspace}</div>
    </div> : <>
      {titleBar}
      <div className="app-body">{sidebarElement}{workspace}</div>
    </>}
    {sidebarOverlay && !compact && <div className="app-scrim" aria-hidden="true" onMouseDown={dismissOverlay}/>}

    <SearchDialog open={searchOpen} onClose={() => setSearchOpen(false)} sessions={sessions} sections={projects} transcripts={searchTranscripts}
      onOpen={openResult} fallbackFocusRef={sheet}/>
    <SettingsDialog open={settingsOpen} onClose={() => setSettingsOpen(false)} fallbackFocusRef={sheet} theme={theme} onTheme={setTheme}
      setup={setup} installing={installing} onInstall={() => void install()} onCheckAgain={refreshSetup}
      onPollLanguageModels={pollLanguageModels} onDownloadLanguageModels={backend.downloadLanguageModels}
      onPollSpeechDevice={pollSpeechDevice} onTestSpeechDevices={testSpeechDevices} languages={languages}
      settings={settings} onSaveSettings={saveSettings} error={settingsOpen ? dialogError : undefined}/>
    <NameDialog state={dialog} busy={busy} error={dialog ? dialogError : ''} fallbackFocusRef={sheet}
      onChange={value => setDialog(current => current && { ...current, value })} onClose={() => setDialog(null)} onSubmit={event => void submitDialog(event)}/>
    <DeleteRecordingDialog target={deletion} busy={busy} error={deletion ? dialogError : ''} restoreFocusRef={deletionFocus} fallbackFocusRef={sheet}
      onClose={() => setDeletion(null)} onDelete={() => void deleteRecording()}/>
    {/* Always mounted, so screen readers announce each notice as it appears. */}
    <div className="app-toast-region" role="status">{notice && <div className="app-toast">{notice}</div>}</div>
  </div>;
}
