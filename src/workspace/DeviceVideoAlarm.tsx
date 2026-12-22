import { Icon } from '../icons';
import { formatTimer } from '../review';
import { NAMES } from './types';
import type { DeviceVideoAlarmProps } from './types';
import './workspace.css';

/**
 * The red banner over the live preview while a recorded Android or Quest device's video is lost: since when, on the
 * take's timer, and what still records. The PC sounds an alarm and the taskbar button flashes meanwhile; Dismiss
 * silences both for this loss, and the banner stays, still, until the video is back. An alert, so it is announced.
 */
export function DeviceVideoAlarm({ sourceName, lostAtMs, hasMicrophone, muted = false, dismissed = false, onDismiss }: DeviceVideoAlarmProps) {
  const since = lostAtMs === undefined ? undefined : formatTimer(lostAtMs);
  const meanwhile = !hasMicrophone ? 'waiting for it to come back' : muted ? 'microphone muted' : 'recording microphone only';
  return <div className="cr-video-alarm" role="alert" data-dismissed={dismissed || undefined}>
    <Icon name="warning" strokeWidth={2}/>
    <p><strong>{NAMES.deviceVideoLost(sourceName, since)}</strong> · {meanwhile}</p>
    {!dismissed && <button type="button" className="cr-btn" aria-label={NAMES.dismissAlarm} onClick={onDismiss}>Dismiss</button>}
  </div>;
}
