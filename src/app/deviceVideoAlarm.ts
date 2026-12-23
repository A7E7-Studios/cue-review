import type { DeviceLink } from '../backend';
import type { ToneContext } from './deviceLinkSounds';

/** The alarm starts this long after a device's last frame, so a drop that is back at once only plays the lost and reconnected sounds. */
export const ALARM_AFTER_MS = 3000;
/** And repeats this often until the video is back or Dismiss. */
export const ALARM_EVERY_MS = 3000;
/** A hi-lo siren: B5 and G5 alternating, square waves, louder than the lost and reconnected sounds. */
export const ALARM_TONES: readonly number[] = [987.77, 783.99, 987.77, 783.99];
const TONE_S = 0.14;
const GAP_S = 0.02;
const PEAK_GAIN = 0.5;

/** Plays the alarm's tones on `context`, from now. */
export function playAlarm(context: ToneContext) {
  const start = context.currentTime + 0.01;
  ALARM_TONES.forEach((frequency, index) => {
    const at = start + index * (TONE_S + GAP_S);
    const oscillator = context.createOscillator();
    const gain = context.createGain();
    oscillator.type = 'square';
    oscillator.frequency.setValueAtTime(frequency, at);
    // A short rise and fall, so the tone does not click.
    gain.gain.setValueAtTime(0, at);
    gain.gain.linearRampToValueAtTime(PEAK_GAIN, at + 0.01);
    gain.gain.setValueAtTime(PEAK_GAIN, at + TONE_S - 0.02);
    gain.gain.linearRampToValueAtTime(0, at + TONE_S);
    oscillator.connect(gain);
    gain.connect(context.destination);
    oscillator.start(at);
    oscillator.stop(at + TONE_S + 0.01);
  });
}

/** What the banner shows: `alarming` once the video has been lost for ALARM_AFTER_MS, `dismissed` after Dismiss for this loss. */
export interface DeviceVideoAlarmState { alarming: boolean; dismissed: boolean }

export interface DeviceVideoAlarm {
  /**
   * Takes the status's `device` after each poll: a loss starts the alarm's countdown, the video's return ends the alarm.
   * `lostAtMs` and `elapsedMs` are the last frame and now on the take's clock: the countdown leaves out the time between
   * them, so a loss noticed later than ALARM_AFTER_MS (a stalled stream) alarms at once. A `lostAtMs` other than before is
   * a new loss, whose return in between no poll saw.
   */
  update(device: DeviceLink | undefined, lostAtMs?: number, elapsedMs?: number): void;
  /** Silences the alarm and the flash until the next loss; the banner stays until the video is back. */
  dismiss(): void;
  /** Ends the alarm and the flash, and closes the audio context. */
  dispose(): void;
}

export interface DeviceVideoAlarmOptions {
  /**
   * `true` flashes the app's taskbar button, `false` stops it. Asked again with each alarm, since the system ignores it
   * while the app is in front and ends the flash once it comes there.
   */
  attention: (on: boolean) => void;
  /** Called with the new state at each change. */
  onChange: (state: DeviceVideoAlarmState) => void;
  /** Makes the audio context, on the first alarm; a real AudioContext by default. */
  createContext?: () => ToneContext;
}

/**
 * The alarm for a recording whose Android or Quest video is lost (the status's `device` is `reconnecting`): from
 * ALARM_AFTER_MS after the last frame, it sounds every ALARM_EVERY_MS and flashes the taskbar button, until `device` is anything else or
 * Dismiss. The app has had the Record click by then, so the audio context may play.
 */
export function createDeviceVideoAlarm({ attention, onChange, createContext = () => new AudioContext() }: DeviceVideoAlarmOptions): DeviceVideoAlarm {
  let lost = false;
  let lostAt: number | undefined;
  let alarming = false;
  let dismissed = false;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let context: ToneContext | undefined;
  const cancel = () => { if (timer !== undefined) clearTimeout(timer); timer = undefined; };
  const sound = () => {
    try {
      context ??= createContext();
      if (context.state === 'suspended') void context.resume().catch(() => {});
      playAlarm(context);
    } catch {
      // No audio output: the banner and the flash still show it.
    }
  };
  const ring = () => { attention(true); sound(); timer = setTimeout(ring, ALARM_EVERY_MS); };
  /** Ends this loss's alarm; the flash stops if it still runs. */
  const end = () => {
    cancel();
    const flashing = alarming && !dismissed;
    const changed = alarming || dismissed;
    alarming = false; dismissed = false;
    if (flashing) attention(false);
    if (changed) onChange({ alarming, dismissed });
  };
  return {
    update(device, lostAtMs, elapsedMs = lostAtMs) {
      const now = device === 'reconnecting';
      const again = now && lostAtMs !== undefined && lostAt !== undefined && lostAtMs !== lostAt;
      lostAt = now ? lostAtMs ?? lostAt : undefined;
      if (now === lost && !again) return;
      lost = now;
      end();
      const lostForMs = Math.max(0, (elapsedMs ?? 0) - (lostAt ?? elapsedMs ?? 0));
      if (lost) timer = setTimeout(() => { alarming = true; onChange({ alarming, dismissed }); ring(); }, Math.max(0, ALARM_AFTER_MS - lostForMs));
    },
    dismiss() {
      if (!alarming || dismissed) return;
      cancel();
      dismissed = true;
      attention(false);
      onChange({ alarming, dismissed });
    },
    dispose() {
      lost = false; lostAt = undefined;
      end();
      void context?.close().catch(() => {});
      context = undefined;
    },
  };
}
