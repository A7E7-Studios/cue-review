// Frozen contracts for the Float v2 Phase 1 components (docs/IMPLEMENTATION-PLAN.md).
// Each component is built and tested alone against these props, then mounted by WP G.
// Request changes through the coordinator.
import type { ReactNode, Ref, RefObject, VideoHTMLAttributes } from 'react';
import type { CaptureSource, Microphone, Project, Segment, Session, Settings, SetupStatus, SpeechLanguage, TakeMark, Transcript } from '../backend';
import type { Platform, WindowTheme } from '../chrome/windowApi';

/** What the media slot and the controls under it show (decision 6). */
export type WorkspaceMode = 'draft' | 'recording' | 'review';

/** Windows: custom title bar. macOS and Linux: toolbar without window controls (decision 9). */
export interface TitleBarProps {
  platform: Platform;
  sidebarVisible: boolean;
  /** Labelled NAMES.hideSidebar or NAMES.showSidebar. */
  onToggleSidebar: () => void;
  onOpenSettings: () => void;
  /** Compact recording mode: only a drag strip, leaving room for the macOS traffic lights. */
  compact?: boolean;
  /** The window is maximized, so the control reads NAMES.restoreWindow. Tracked internally when omitted. */
  maximized?: boolean;
}

/** The existing Sidebar props, plus the Search row and the collapse control (decision 2). */
export interface SidebarProps {
  sections: Project[];
  sessions: Session[];
  activeId?: string;
  locked: boolean;
  loading: boolean;
  /** Legacy utility buttons below the list; Float v2 moves them to the title bar and passes null. */
  utilities: ReactNode;
  onCollapse: () => void;
  onNew: () => void;
  onOpen: (id: string) => void;
  onRename: (session: Session) => void;
  onRenameSection: (section: Project) => void;
  onCreateSection: (sessionId?: string) => void;
  /** Starts a new session filed in this section; shown as a + on the section's heading. */
  onNewInSection?: (sectionId: string) => void;
  onDeleteSection: (section: Project) => void;
  onDeleteSession: (session: Session) => void;
  onReorder: (ids: string[]) => Promise<boolean>;
  onMove: (sessionId: string, sectionId: string | null) => Promise<boolean>;
  /** Opens the search window; shown as the Search row under New session. */
  onSearch?: () => void;
  /** Render the NAMES.hideSidebar button inside the sidebar (macOS panel). Defaults to true. */
  showCollapse?: boolean;
  /** macOS reserves the traffic-light row at the top of the panel. */
  platform?: Platform;
}

/** Title row: title, open folder and the "Copy for agent" accent pill. No metadata chips (decision 3). */
export interface SessionHeaderProps {
  /** The session name, or NAMES.newRecording for a draft. */
  title: string;
  /** A draft shows a plain title and no actions. */
  draft: boolean;
  /** In review the h1 holds a button titled "Rename recording". */
  renameDisabled: boolean;
  onRename: () => void;
  onOpenFolder: () => void;
  /** Disabled while recording or processing (decision 10). */
  copyDisabled: boolean;
  /** Another action is under way: the pill stays focusable but inert (aria-disabled). */
  copyBusy?: boolean;
  onCopyForAgent: () => void;
  /** Device video missing from the session, in ms (its `deviceGaps` summed): a note under the title, NAMES.deviceVideoMissing. None when 0 or absent. */
  deviceVideoMissingMs?: number;
}

export interface MediaEmptyState { title: string; detail?: string }
/** The single-border, top-aligned video or live preview, sized with a ResizeObserver (decision 1). */
export interface MediaStageProps {
  mode: WorkspaceMode;
  /** Live preview image (draft and recording). Its alt text is NAMES.livePreview(sourceName). */
  previewUrl?: string;
  /** Captured source, also shown as the "Live · {name}" badge while recording. */
  sourceName?: string;
  previewError?: string;
  /** The live preview image failed to load its stream; the stream hook reconnects it. */
  onPreviewError?: () => void;
  /** No drawable first frame arrived; identifies the exact image connection that timed out. */
  onPreviewTimeout?: (url: string) => void;
  /** Offered as NAMES.retryPreview beside a preview error: starts the preview again. */
  onRetryPreview?: () => void;
  /** Review video source (`videoUrl(session.videoPath)`). */
  videoSrc?: string;
  /** Changing it remounts the <video>, for example to restore playback after a failed delete. */
  videoKey?: string;
  videoRef?: Ref<HTMLVideoElement>;
  /** Forwarded to the <video>: time, metadata, play, pause, ended, click and error handlers. */
  videoProps?: Omit<VideoHTMLAttributes<HTMLVideoElement>, 'src'>;
  /** Shown when there is no preview or video to show. */
  empty?: MediaEmptyState;
  /** Focus mode: the transcript is hidden and the video takes the freed space. */
  focused?: boolean;
}

/** A visually hidden native range labelled NAMES.playbackPosition, with speech, take ticks and progress drawn over it. */
export interface ScrubberProps {
  timeMs: number;
  durationMs: number;
  /** Speech ranges; the played part is drawn in the accent. */
  segments: Pick<Segment, 'startMs' | 'endMs'>[];
  /** Take starts. Take 1 draws no tick. */
  takes?: TakeMark[];
  onSeek: (ms: number) => void;
  disabled?: boolean;
}

/** Review controls: scrubber, play, time, speed and focus (decision 6). The recording bar sits under them. */
export interface PlaybackBarProps {
  timeMs: number;
  durationMs: number;
  segments: Pick<Segment, 'startMs' | 'endMs'>[];
  takes?: TakeMark[];
  onSeek: (ms: number) => void;
  playing: boolean;
  /** False when the session has no playable video. */
  canPlay: boolean;
  onTogglePlay: () => void;
  /** One of PLAYBACK_SPEEDS; the button is labelled NAMES.playbackSpeed(speed) and opens NAMES.playbackSpeedList. */
  speed: number;
  onSpeed: (speed: number) => void;
  /** Whether Focus video hides both sidebars; the NAMES.focusVideo toggle shows it as pressed. */
  focused: boolean;
  onToggleFocus: () => void;
}

export type CaptureMenu = 'source' | 'microphone';
/**
 * The recording bar, named NAMES.recordingBar: source and microphone pickers and Record in a draft,
 * Record more in review. Keeps the `.source-trigger` and `.mic-trigger` hooks.
 */
export interface CaptureControlsProps {
  /** Every listed source, including a placeholder for a missing previous choice. */
  sources: CaptureSource[];
  /** The selected source, possibly that placeholder. */
  source?: CaptureSource;
  microphones: Microphone[];
  /** '' is "No microphone"; undefined means the list has not loaded yet. */
  microphoneId?: string;
  microphoneUnavailable: boolean;
  systemAudio: boolean;
  muted: boolean;
  /** The open picker, controlled so Escape can close it and refocus its trigger. */
  menu: CaptureMenu | null;
  onMenu: (menu: CaptureMenu | null) => void;
  sourceTriggerRef?: Ref<HTMLButtonElement>;
  microphoneTriggerRef?: Ref<HTMLButtonElement>;
  onSelectSource: (id: string) => void;
  onSelectMicrophone: (id: string) => void;
  onSystemAudio: (enabled: boolean) => void;
  onMuted: (muted: boolean) => void;
  onRefreshSources: () => void;
  onRefreshMicrophones: () => void;
  /** Disables the source picker (recording or busy). */
  locked: boolean;
  /** Disables the microphone picker. */
  busy: boolean;
  /** Review: Record continues the session as a new take, and its tooltip says so. */
  review?: boolean;
  /** NAMES.record, NAMES.pleaseWait or NAMES.transcribing in a draft; NAMES.recordMore in review. */
  recordLabel: string;
  recordDisabled: boolean;
  /** Recording is starting: Record and the error's New recording stay focusable but inert (aria-disabled). */
  recordBusy?: boolean;
  onRecord: () => void;
  /** Why Record more failed, shown under the bar as an alert, with NAMES.newRecording and NAMES.dismissError. */
  recordMoreError?: string;
  /** Starts a new recording instead of another take. */
  onNewRecording?: () => void;
  onDismissRecordMoreError?: () => void;
}

/** The red banner over the live preview while a recorded Android or Quest device's video is lost; an alert. */
export interface DeviceVideoAlarmProps {
  /** The recorded source, named in NAMES.deviceVideoLost(sourceName, since). */
  sourceName: string;
  /** When the device's last frame came, in ms on the take's timer: "since 08:52". Left out when unknown. */
  lostAtMs?: number;
  /** The take records a microphone: "· recording microphone only"; otherwise "· waiting for it to come back". */
  hasMicrophone: boolean;
  /** The microphone is muted: "· microphone muted". */
  muted?: boolean;
  /** Dismiss was clicked for this loss: the alarm is silent and the button gone; the banner stays, without its pulse. */
  dismissed?: boolean;
  /** Labelled NAMES.dismissAlarm. */
  onDismiss: () => void;
}

/** The dark dock that replaces the playback bar while recording (decision 6). No progress bar. */
export interface RecordingDockProps {
  elapsedMs: number;
  /** The take being recorded, named only in the timer's name NAMES.takeTimer(take). 1 for a first recording. */
  take: number;
  /** Linear RMS, 0 to 1: the loudest since the last status. The meter is labelled NAMES.microphoneLevel and reads it in dBFS; hidden when there is no live microphone. */
  audioLevel?: number;
  /** The locked source, shown as a disabled button. */
  sourceName: string;
  /** The source is an Android or Quest device whose video is lost: the source reads NAMES.reconnectingTo(sourceName) in the warning tone, and a status announces it. */
  reconnecting?: boolean;
  hasMicrophone: boolean;
  /** The recorded microphone's device name; the chip shows its short form and its tooltip the whole name. */
  microphoneName?: string;
  /** The microphone chip: a toggle labelled NAMES.muteMicrophone with aria-pressed, reading NAMES.muted while muted. */
  muted: boolean;
  onMuted: (muted: boolean) => void;
  /** Labelled NAMES.compact or NAMES.expand. */
  compact: boolean;
  onToggleCompact: () => void;
  /** Stop is under way. Stop stays visible and focusable but inert (aria-disabled). */
  stopDisabled: boolean;
  /** Labelled NAMES.stop. */
  onStop: () => void;
}

/** The transcript column (decisions 4, 10 and 12). */
export interface TranscriptPaneProps {
  mode: WorkspaceMode;
  /** A new value asks for Find (Ctrl/⌘+F): it opens, or its field takes focus. */
  findRequest?: number;
  /** The saved transcript, or during recording the live one. */
  transcript: Transcript;
  /** Playback time in review, elapsed time on the combined timeline while recording. */
  timeMs: number;
  /** Seek handler for NAMES.seekTo and NAMES.seekToWord. Words are inert while recording. */
  onSeek: (ms: number) => void;
  /** The only status chip: shown while recording or processing, never once ready. */
  status?: 'recording' | 'processing';
  /**
   * The take being recorded: its divider, its finished stretches as rows, and its words still being heard in the live box with its note.
   * Its language is its mark's, else the transcript's own `language`.
   */
  liveTake?: TakeMark;
  /** Names for the language codes on the take dividers ("German, detected") and track tags; a code without a name shows the code. */
  languages?: SpeechLanguage[];
  /** Live transcription problem, shown as a status note. */
  liveError?: string;
  /** Shown in the body when there are no segments. */
  emptyMessage?: string;
  /** Inline error with NAMES.retryTranscription. */
  error?: string;
  onRetry?: () => void;
  retryDisabled?: boolean;
  /** Another action is under way: Retry stays focusable but inert (aria-disabled). */
  retryBusy?: boolean;
}

/** Settings → Appearance, capability statuses, technical details, the transcription language, model, device and models, and the vocabulary (decision 14, C5). */
export interface SettingsDialogProps {
  open: boolean;
  onClose: () => void;
  fallbackFocusRef?: RefObject<HTMLElement | null>;
  theme: WindowTheme;
  onTheme: (theme: WindowTheme) => void;
  /** null before the desktop app has reported its tools. */
  setup: SetupStatus | null;
  installing: boolean;
  onInstall: () => void;
  onCheckAgain: () => void;
  /**
   * Reads the language models' states alone and puts them into `setup`: right after the language
   * changes or a download starts, then about each second while one downloads, the next read only
   * after the last reply. Settles once the reply is applied or ignored.
   */
  onPollLanguageModels: () => Promise<void>;
  /** Starts the language models' downloads, or starts them again after a failure; rejects with a message to show (e.g. while transcription is not installed). */
  onDownloadLanguageModels: () => Promise<void>;
  /**
   * Reads the speech device alone and puts it into `setup.speechDevice`: right after the graphics card
   * is switched on or off, then about each second while it is measuring, the next read only after the
   * last reply. Settles once the reply is applied or ignored.
   */
  onPollSpeechDevice: () => Promise<void>;
  /** Starts measuring the devices again and puts the returned status, now measuring, into `setup.speechDevice`; rejects with a message to show (e.g. while recording). */
  onTestSpeechDevices: () => Promise<void>;
  /** Every language the speech model knows, offered after Auto; empty until loaded. */
  languages: SpeechLanguage[];
  /** null until loaded. */
  settings: Settings | null;
  onSaveSettings: (settings: Settings) => Promise<void>;
  error?: string;
}

/**
 * Accessible names the app, src/*.test.tsx and scripts/verify-*.cjs find controls by.
 * Keep them exact: a renamed control breaks those lookups.
 */
export const NAMES = {
  // Window chrome
  titleBar: 'Title bar',
  toolbar: 'Toolbar',
  minimizeWindow: 'Minimize window',
  maximizeWindow: 'Maximize window',
  restoreWindow: 'Restore window',
  closeWindow: 'Close window',
  searchRecordings: 'Search recordings',
  /** The search window and the sidebar row that opens it. */
  search: 'Search',
  searchPlaceholder: 'Search recordings and transcripts',
  searchResults: 'Search results',
  searchRecent: 'Recent',
  searchRecordingsGroup: 'Recordings',
  searchLinesGroup: 'In transcripts',
  settings: 'Settings',
  showSidebar: 'Show sidebar',
  hideSidebar: 'Hide sidebar',

  // Sidebar
  recordings: 'Recordings',
  newRecording: 'New recording',
  newSession: 'New session',
  newSection: 'New section',
  /** The menu item that names a new section in a dialog. */
  newSectionItem: 'New section…',
  newSessionInSection: (name: string) => `New session in ${name}`,
  recents: 'Recents',
  section: (name: string) => `Section: ${name}`,
  sectionOptions: (name: string) => `Section options for ${name}`,
  recordingOptions: 'Recording options',
  recordingActions: 'Recording actions',
  sectionActions: 'Section actions',
  sidebarActions: 'Sidebar actions',
  moveToSection: 'Move to section',
  rename: 'Rename',
  moveUp: 'Move up',
  moveDown: 'Move down',
  deleteSectionItem: 'Delete section…',
  deleteRecordingItem: 'Delete recording…',
  noRecordings: 'No recordings',
  noMatches: 'No matches',

  // Session header
  renameRecording: 'Rename recording',
  openRecordingFolder: 'Open recording folder',
  copyForAgent: 'Copy for agent',
  /** The note under the title of a session whose device was lost while it was recorded: "12 s of device video missing". */
  deviceVideoMissing: (duration: string) => `${duration} of device video missing`,

  // Media
  capturePreview: 'Capture preview',
  recordingVideo: 'Recording video',
  livePreview: (source: string) => `Live preview of ${source}`,
  retryPreview: 'Retry preview',

  // Playback
  playback: 'Playback',
  play: 'Play',
  pause: 'Pause',
  playbackPosition: 'Playback position',
  playbackSpeed: (speed: number) => `Playback speed ${speed}×`,
  playbackSpeedList: 'Playback speed',
  normalSpeed: 'Normal',
  focusVideo: 'Focus video',
  /** Focus video's tooltip while it is pressed. */
  leaveFocus: 'Show the sidebars again (Esc)',
  recordMore: 'Record more',

  // Recording bar (capture controls)
  recordingBar: 'Recording bar',
  record: 'Record',
  pleaseWait: 'Please wait…',
  transcribing: 'Transcribing…',
  captureSources: 'Capture sources',
  refreshCaptureDevices: 'Refresh capture devices',
  unavailableSource: (name: string) => `${name} · unavailable`,
  includeSystemAudio: 'Include system audio',
  includeDeviceAudio: 'Include device audio',
  microphoneOptions: 'Microphone options',
  refreshMicrophones: 'Refresh microphones',
  noMicrophone: 'No microphone',
  microphoneUnavailable: 'Microphone unavailable',
  previousMicrophoneUnavailable: 'Previously selected microphone · unavailable',
  muted: 'Muted',
  muteMicrophone: 'Mute microphone',

  // Recording dock
  recordingControls: 'Recording controls',
  takeTimer: (take: number) => `Take ${take} elapsed time`,
  microphoneLevel: 'Microphone level',
  compact: 'Compact',
  expand: 'Expand',
  stop: 'Stop',
  /** The dock's source while its device is lost, and the status that announces it. */
  reconnectingTo: (source: string) => `Reconnecting to ${source}…`,
  /** The alarm banner over the preview while a recorded device's video is lost, and its Dismiss. */
  deviceVideoLost: (source: string, since?: string) => since ? `${source} video lost since ${since}` : `${source} video lost`,
  dismissAlarm: 'Dismiss alarm',

  // Transcript
  transcript: 'Transcript',
  findInTranscript: 'Find in transcript',
  /** A row's time; in a take transcribed from two tracks it names the row's track: "Seek to 0:21, microphone". */
  seekTo: (time: string, track?: string) => track ? `Seek to ${time}, ${track}` : `Seek to ${time}`,
  seekToWord: (word: string, time: string) => `Seek to ${word} at ${time}`,
  returnToPlayback: 'Return to playback',
  backToLive: 'Back to live',
  retryTranscription: 'Retry transcription',

  // Dialogs and notices
  settingsDialog: 'Settings',
  closeSettings: 'Close settings',
  appearance: 'Appearance',
  installTranscription: 'Install transcription',
  downloadingSpeechTools: 'Downloading speech tools…',
  checkAgain: 'Check again',
  reviewSetup: 'Review setup',
  language: 'Language',
  /** The Model select, Standard or Large, shown on a graphics card fast enough for Large. */
  model: 'Model',
  useGraphicsCard: 'Use the graphics card',
  testGraphicsCard: 'Test the graphics card again',
  modelDownload: (model: string) => `${model} download`,
  retryModelDownload: 'Try again',
  downloadModel: 'Download',
  vocabulary: 'Vocabulary',
  nameField: 'Name',
  save: 'Save',
  cancel: 'Cancel',
  renameSectionDialog: 'Rename section',
  recordingNameDialog: 'Recording name',
  deleteRecordingDialog: 'Delete recording?',
  deleteRecording: 'Delete recording',
  dismissError: 'Dismiss error',
} as const;

/** Names the current UI and scripts still use, removed during v0.2.0: markers (decision 5, WP G and H) and the sidebar theme toggle (decision 14). */
export const RETIRED_NAMES = {
  addMarker: 'Add marker',
  addMarkerDialog: 'Add marker',
  markerNote: 'Note',
  useLightTheme: 'Use light theme',
  useDarkTheme: 'Use dark theme',
} as const;

/** Class and attribute hooks scripts/verify-*.cjs select by, besides `video` and `h1 button` (rename). Keep them on the same elements. */
export const HOOKS = {
  sessionRow: 'session',
  sectionToggle: 'section-toggle',
  recentsHeading: 'recents-heading',
  recordingSection: 'recording-section',
  sideTools: 'side-tools',
  sourceTrigger: 'source-trigger',
  micTrigger: 'mic-trigger',
  previewImage: 'preview-image',
  word: 'word',
  sessionId: 'data-session-id',
  sectionId: 'data-section-id',
} as const;
