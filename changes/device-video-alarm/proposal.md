---
title: Sound an alarm while a device recording has no video
capabilities:
  - capture/device-reconnect
---
# Sound an alarm while a device recording has no video

## Why

The owner reviewed in a Quest 3 for 21 minutes, and the take kept only the first 8:52 of video.
The ADB server had been stopped under the running recording, scrcpy ended with it, and the rest
was microphone over a black screen. Nothing told the reviewer, who wore the headset, so they found
out at the end. The reconnect of `device-capture-reconnect` picks a dropped device up again, but
for as long as that takes, nothing but one short sound tells a reviewer in a headset. And a Quest's capture that stays up but stops delivering frames (a
sleeping headset, a stalled stream) records a frozen frame with no signal at all.

## What changes

- While a device take has no device video for more than 3 s, the PC sounds a loud alarm every
  3 s, a red banner over the preview reads "Quest 3 video lost since 08:52 · recording microphone
  only", and the app's taskbar button flashes while another window is in front, until device video
  resumes. Without a microphone, or with it muted, the banner says so instead. Scenarios: The
  device video is lost for longer than a moment; The video is lost while no microphone records.
- Dismiss on the banner silences the alarm and the flash for this loss; the banner stays until
  the video is back, and a later loss alarms again. Scenario: The reviewer dismisses the alarm.
- A Quest's capture that delivers no new frame for 5 s counts as lost: it is ended and the Quest
  recorded again, as after a drop, black in between, and the alarm starts at once. Scenario: The
  Quest stops sending frames. A phone is not judged by its frames. Scenario: A phone rests on one
  screen.

## Review

With the headset: leave the USB cable out for more than 3 s, and let the Quest stop sending frames
(asleep) for more than 5 s. The alarm is loud enough to hear and ends when the video is back. At the
desk: the red banner says since when the video is lost, the taskbar button flashes while another
window is in front, also with CueReview minimized for more than 5 minutes, Dismiss silences both
until the next loss while the banner stays, and a phone resting on one screen raises no alarm.

## Settled questions

- **Q1 What gets the reviewer's attention**: an alarm until the video is back: a loud alarm
  repeating every few seconds, a red banner over the preview and a flashing taskbar button, until
  the video returns or Dismiss. Rejected: a spoken warning; one sound and the banner.
- **Q2 A capture that runs without new frames**: alert after 5 s without a frame. Rejected: alert
  only when the capture stops.
- **Q3 The recording meanwhile**: keep recording; the microphone continues and the device is
  recorded again into the same take, black where its video is missing. Rejected: stop after a
  minute.
- **Q4 Dismiss**: silent until the next loss; the banner stays until the video returns. Rejected:
  alarm again after a minute.
- **Q5 Which recordings**: Android and Quest devices only. Rejected: every source.
- **Q6 Where**: its own change on top of `device-capture-reconnect`, merged after it, with the
  ADB wait fixed here. Rejected: inside that change.

## Calls for the owner

- The alarm starts 3 s after the last frame and repeats every 3 s, so a drop that is back within
  3 s plays only the lost and reconnected sounds, and a Quest that stalls, noticed after 5 s,
  alarms at once. It is a hi-lo siren: four 140 ms square-wave tones,
  B5 and G5 alternating, at about twice the loudness of those sounds, on the PC's default output.
- "Since" is the last frame the PC received from a Quest, on the take's timer (to the second on
  Windows, where scrcpy reports its frames every second; for a phone and elsewhere, when the
  device was lost). Without a microphone the banner reads "· waiting for it to come back" instead,
  and while it is muted "· microphone muted".
- The banner lies across the top of the preview, in place of the Live badge, in the alarm red
  (`#B42318`) with white text, and its ring in the record red pulses until Dismiss (it holds still under reduced motion). In compact mode it sits
  above the dock.
- The taskbar flash is Windows' attention flash: it does not show while CueReview is in front,
  and it is asked for again with each alarm, so it starts within 3 s of another window coming to the
  front. On macOS the Dock icon bounces once with each alarm.
- After Dismiss, the keyboard focus goes to the page and not to Stop, so a second press of Enter
  does not end the recording.
- **The frame check judges a Quest only.** It carries out Q2 where it holds: a worn Quest draws
  every frame anew (in a Quest 3 take of 531 s no two frames were more than 0.05 s apart), while a
  phone sends none on a still screen, where the check would have cut the take into pieces and
  sounded the alarm every few seconds. The cost: a phone's stream that stalls without ending goes
  unnoticed, as before. scrcpy's log names the device.
- The frame check runs on Windows only. scrcpy is started with `--print-fps`, and its log gains
  one line a second; on macOS and Linux scrcpy buffers that log, so a stall there is noticed only
  when scrcpy ends.
- A stalled capture is ended and started again rather than left running, so the stretch is black
  like any gap. A Quest that sends no first frame after the restart (a headset asleep) stays lost,
  and alarming, until it does.
  One that stalls again and again is started again after a growing wait, up to 10 s.
- The wait for a starting ADB server, planned here in Q6, is part of `device-capture-reconnect`,
  whose own scenario needs it.

## Out of scope

- An alarm for displays, windows and cameras (Q5).
- Why the ADB server stopped: here, a test of another change; the device-discovery change covers
  listing a device while the server starts.
