import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { DeviceVideoAlarm } from './DeviceVideoAlarm';
import { MediaStage } from './MediaStage';
import { NAMES } from './types';

describe('DeviceVideoAlarm', () => {
  it('says since when the video is lost', async () => {
    const onDismiss = vi.fn();
    const user = userEvent.setup();
    render(<DeviceVideoAlarm sourceName="Quest 3" lostAtMs={532_400} hasMicrophone onDismiss={onDismiss}/>);
    const alert = screen.getByRole('alert');
    expect(alert).toHaveTextContent('Quest 3 video lost since 08:52 · recording microphone only');
    await user.click(screen.getByRole('button', { name: NAMES.dismissAlarm }));
    expect(onDismiss).toHaveBeenCalledOnce();
  });

  it('stays without its button after Dismiss, and says what records without a microphone', () => {
    const { rerender } = render(<DeviceVideoAlarm sourceName="Pixel 8" hasMicrophone={false} onDismiss={() => {}}/>);
    expect(screen.getByRole('alert')).toHaveTextContent(/^Pixel 8 video lost · waiting for it to come back/);
    rerender(<DeviceVideoAlarm sourceName="Pixel 8" lostAtMs={4_000} hasMicrophone={false} dismissed onDismiss={() => {}}/>);
    expect(screen.getByRole('alert')).toHaveTextContent('Pixel 8 video lost since 00:04');
    expect(screen.getByRole('alert')).toHaveAttribute('data-dismissed');
    expect(screen.queryByRole('button', { name: NAMES.dismissAlarm })).not.toBeInTheDocument();
  });

  it('says that the microphone is muted', () => {
    const { rerender } = render(<DeviceVideoAlarm sourceName="Quest 3" lostAtMs={4_000} hasMicrophone muted onDismiss={() => {}}/>);
    expect(screen.getByRole('alert')).toHaveTextContent('Quest 3 video lost since 00:04 · microphone muted');
    rerender(<DeviceVideoAlarm sourceName="Quest 3" lostAtMs={4_000} hasMicrophone onDismiss={() => {}}/>);
    expect(screen.getByRole('alert')).toHaveTextContent('recording microphone only');
  });

  it('takes the Live badge’s place over the preview', () => {
    const alarm = <DeviceVideoAlarm sourceName="Quest 3" lostAtMs={0} hasMicrophone onDismiss={() => {}}/>;
    const { rerender } = render(<MediaStage mode="recording" previewUrl="http://127.0.0.1:9999/live" sourceName="Quest 3"/>);
    expect(screen.getByText('Live · Quest 3')).toBeVisible();
    rerender(<MediaStage mode="recording" previewUrl="http://127.0.0.1:9999/live" sourceName="Quest 3" alarm={alarm}/>);
    const preview = screen.getByRole('region', { name: NAMES.capturePreview });
    expect(preview).toContainElement(screen.getByRole('alert'));
    expect(screen.queryByText('Live · Quest 3')).not.toBeInTheDocument();
  });
});
