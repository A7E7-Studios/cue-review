import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ALARM_AFTER_MS, ALARM_EVERY_MS, ALARM_TONES, createDeviceVideoAlarm } from './deviceVideoAlarm';
import type { DeviceVideoAlarmState } from './deviceVideoAlarm';
import type { ToneContext } from './deviceLinkSounds';

/** An AudioContext stand-in that counts the alarms started on it, by their tones. */
function fakeContext() {
  const tones: number[] = [];
  const param = () => ({ setValueAtTime: vi.fn(), linearRampToValueAtTime: vi.fn() });
  const context = {
    currentTime: 0, state: 'running', destination: {} as AudioNode,
    resume: vi.fn(async () => {}), close: vi.fn(async () => {}),
    createOscillator: () => {
      const frequency = { setValueAtTime: vi.fn((value: number) => { tones.push(value); }) };
      return { type: 'sine', frequency, connect: vi.fn(), start: vi.fn(), stop: vi.fn() } as unknown as OscillatorNode;
    },
    createGain: () => ({ gain: param(), connect: vi.fn() }) as unknown as GainNode,
  } satisfies ToneContext;
  return { context, alarms: () => tones.length / ALARM_TONES.length };
}

function setup() {
  const { context, alarms } = fakeContext();
  const attention = vi.fn<(on: boolean) => void>();
  const states: DeviceVideoAlarmState[] = [];
  const alarm = createDeviceVideoAlarm({ attention, onChange: state => states.push(state), createContext: () => context });
  return { alarm, alarms, attention, states, context };
}

describe('device video alarm', () => {
  beforeEach(() => { vi.useFakeTimers(); });
  afterEach(() => { vi.useRealTimers(); });

  it('sounds every 3 s from 3 s after the loss until the video is back', () => {
    const { alarm, alarms, attention, states } = setup();
    alarm.update('connected');
    alarm.update('reconnecting');
    // A drop that is back within 3 s raises no alarm.
    vi.advanceTimersByTime(ALARM_AFTER_MS - 1);
    alarm.update('connected');
    vi.advanceTimersByTime(10 * ALARM_EVERY_MS);
    expect(alarms()).toBe(0);
    expect(attention).not.toHaveBeenCalled();
    expect(states).toEqual([]);
    // One that is not: the banner, the flash and the first alarm at 3 s, then one every 3 s, over any number of polls.
    alarm.update('reconnecting');
    vi.advanceTimersByTime(ALARM_AFTER_MS);
    expect(states).toEqual([{ alarming: true, dismissed: false }]);
    expect(attention.mock.calls).toEqual([[true]]);
    expect(alarms()).toBe(1);
    alarm.update('reconnecting');
    vi.advanceTimersByTime(2 * ALARM_EVERY_MS);
    expect(alarms()).toBe(3);
    // The flash is asked for with each alarm: the system ignores it while the app is in front.
    expect(attention.mock.calls).toEqual([[true], [true], [true]]);
    // The video is back: the alarm, the flash and the banner stop.
    alarm.update('connected');
    expect(states.at(-1)).toEqual({ alarming: false, dismissed: false });
    expect(attention.mock.calls).toEqual([[true], [true], [true], [false]]);
    vi.advanceTimersByTime(10 * ALARM_EVERY_MS);
    expect(alarms()).toBe(3);
    expect(attention).toHaveBeenCalledTimes(4);
  });

  it('counts from the last frame, not from when the loss was noticed', () => {
    const { alarm, alarms } = setup();
    // Noticed 1.2 s after the last frame: 1.8 s to go, whatever later polls say.
    alarm.update('reconnecting', 60_000, 61_200);
    alarm.update('reconnecting', 60_000, 62_200);
    vi.advanceTimersByTime(ALARM_AFTER_MS - 1200 - 1);
    expect(alarms()).toBe(0);
    vi.advanceTimersByTime(1);
    expect(alarms()).toBe(1);
    alarm.update('connected');
    // A stalled stream is noticed later than that: the alarm sounds at once.
    alarm.update('reconnecting', 80_000, 85_400);
    vi.advanceTimersByTime(0);
    expect(alarms()).toBe(2);
    alarm.update('connected');
    // A last frame dated after the poll counts as just lost.
    alarm.update('reconnecting', 90_050, 90_000);
    vi.advanceTimersByTime(ALARM_AFTER_MS - 1);
    expect(alarms()).toBe(2);
    vi.advanceTimersByTime(1);
    expect(alarms()).toBe(3);
  });

  it('stays silent after Dismiss until the next loss', () => {
    const { alarm, alarms, attention, states } = setup();
    alarm.update('reconnecting');
    vi.advanceTimersByTime(ALARM_AFTER_MS);
    alarm.dismiss();
    expect(states.at(-1)).toEqual({ alarming: true, dismissed: true });
    expect(attention.mock.calls).toEqual([[true], [false]]);
    vi.advanceTimersByTime(10 * ALARM_EVERY_MS);
    alarm.update('reconnecting');
    expect(alarms()).toBe(1);
    // The video's return ends the banner; the flash already stopped.
    alarm.update('connected');
    expect(states.at(-1)).toEqual({ alarming: false, dismissed: false });
    expect(attention).toHaveBeenCalledTimes(2);
    // A later loss in the same take alarms again.
    alarm.update('reconnecting');
    vi.advanceTimersByTime(ALARM_AFTER_MS);
    expect(states.at(-1)).toEqual({ alarming: true, dismissed: false });
    expect(attention.mock.calls.at(-1)).toEqual([true]);
    expect(alarms()).toBe(2);
  });

  it('alarms again for a second loss whose return no poll saw', () => {
    const { alarm, alarms, attention, states } = setup();
    alarm.update('reconnecting', 60_000, 60_500);
    vi.advanceTimersByTime(ALARM_AFTER_MS);
    alarm.dismiss();
    // Back and lost again between two polls: only the time of the loss tells. A poll without one changes nothing.
    alarm.update('reconnecting', undefined, 64_000);
    expect(states.at(-1)).toEqual({ alarming: true, dismissed: true });
    alarm.update('reconnecting', 64_500, 65_000);
    expect(states.at(-1)).toEqual({ alarming: false, dismissed: false });
    vi.advanceTimersByTime(ALARM_AFTER_MS - 500 - 1);
    expect(alarms()).toBe(1);
    vi.advanceTimersByTime(1);
    expect(alarms()).toBe(2);
    expect(attention.mock.calls.at(-1)).toEqual([true]);
    expect(states.at(-1)).toEqual({ alarming: true, dismissed: false });
  });

  it('ends with the recording and when the app goes', () => {
    const { alarm, alarms, attention, states, context } = setup();
    // Dismiss before the alarm sounds does nothing.
    alarm.update('reconnecting');
    alarm.dismiss();
    expect(states).toEqual([]);
    vi.advanceTimersByTime(ALARM_AFTER_MS);
    // Stop: the status carries no device any more.
    alarm.update(undefined);
    expect(states.at(-1)).toEqual({ alarming: false, dismissed: false });
    expect(attention.mock.calls).toEqual([[true], [false]]);
    alarm.update('reconnecting');
    vi.advanceTimersByTime(ALARM_AFTER_MS);
    alarm.dispose();
    expect(attention.mock.calls.at(-1)).toEqual([false]);
    expect(context.close).toHaveBeenCalledOnce();
    vi.advanceTimersByTime(10 * ALARM_EVERY_MS);
    expect(alarms()).toBe(2);
  });

  it('still shows the banner and flashes without audio output', () => {
    const attention = vi.fn();
    const states: DeviceVideoAlarmState[] = [];
    const alarm = createDeviceVideoAlarm({ attention, onChange: state => states.push(state), createContext: () => { throw new Error('No audio output'); } });
    alarm.update('reconnecting');
    vi.advanceTimersByTime(ALARM_AFTER_MS + ALARM_EVERY_MS);
    expect(states).toEqual([{ alarming: true, dismissed: false }]);
    expect(attention).toHaveBeenCalledWith(true);
  });
});
