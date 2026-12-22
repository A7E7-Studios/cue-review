---
title: Device reconnect
code:
  - src-tauri/src/capture.rs
  - src-tauri/src/device_link.rs
  - src-tauri/src/lib.rs
  - src-tauri/src/models.rs
  - src-tauri/src/store.rs
  - src/backend.ts
  - src/App.tsx
  - src/app/
  - src/workspace/
---
# Device reconnect

## Purpose

An Android phone or a Quest that drops off USB, or a Quest that stops sending frames, in the
middle of a recording does not end the recording. The take keeps the microphone, picks the device up again as
soon as it is back, and shows the missing seconds as black. The reviewer hears when the device
goes and when it returns, an alarm sounds for as long as the video stays lost, and the finished
session says how much device video is missing.

## Requirements

### Requirement: A device that drops is recorded again when it returns
The app SHALL keep a device take recording when its device drops off USB, and record the device
again into the same take as soon as ADB sees it, for as long as the take runs, because a reviewer
in a headset cannot see that the PC lost the device and would otherwise lose the rest of a long
review.

#### Scenario: A Quest drops and comes back in the middle of a take
- **GIVEN** a take records a Quest with a microphone
- **WHEN** the Quest drops off USB and is back a few seconds later
- **THEN** device video resumes in the same take, at its place on the take's timeline
- **AND** the microphone track has no gap
- **PROOF** test: src-tauri/src/device_link.rs::tests::device_recorder_records_again_after_the_device_returns
- **PROOF** test: scripts/verify-device-reconnect.cjs
- **PROOF** headset: open

#### Scenario: The ADB server stopped while the device was away
- **GIVEN** a take records a device, and the ADB server stops while the device is gone
- **WHEN** the device is back, and the ADB server takes longer than 5 s to start again
- **THEN** device video resumes in the same take
- **PROOF** test: src-tauri/src/device_link.rs::tests::asks_adb_long_enough_for_its_server_to_start
- **PROOF** desk: open

#### Scenario: The device is not back before Stop
- **GIVEN** a take records a device that dropped off USB
- **WHEN** the reviewer stops the take before the device is back
- **THEN** the take is ready, with device video up to the drop and the microphone to the end
- **PROOF** test: src-tauri/src/device_link.rs::tests::actual_device_segments_black_out_the_gaps

### Requirement: A Quest that stops sending frames is recorded again
The app SHALL treat a Quest take whose capture delivers no new frame for 5 s as a drop, and end
that capture and record the Quest again, on Windows, because a worn Quest draws every frame anew,
so a stream without frames has stalled, and it records a frozen frame that nothing else tells the
reviewer about.

#### Scenario: The Quest stops sending frames
- **GIVEN** a take records a Quest on Windows
- **WHEN** no new frame arrives from it for 5 s while its capture still runs
- **THEN** the dock says it is reconnecting, the PC sounds as after a drop and the alarm starts at once
- **AND** device video resumes once the Quest sends frames again, black in between
- **PROOF** test: src-tauri/src/device_link.rs::tests::a_quest_without_new_frames_is_recorded_again
- **PROOF** test: src/app/deviceVideoAlarm.test.ts::device video alarm counts from the last frame, not from when the loss was noticed
- **PROOF** test: src-tauri/src/device_link.rs::tests::frames_are_counted_from_the_fps_lines
- **PROOF** headset: open

### Requirement: A phone's still screen is no loss
The app SHALL keep recording an Android phone that sends no frames while its capture runs, because
a phone sends a frame only when its screen changes, and a review often rests on one screen.

#### Scenario: A phone rests on one screen
- **GIVEN** a take records an Android phone
- **WHEN** nothing on its screen changes for longer than 5 s
- **THEN** the take records on in the same capture, with no reconnecting state and no alarm
- **PROOF** test: src-tauri/src/device_link.rs::tests::a_phone_on_a_still_screen_is_not_stalled
- **PROOF** desk: open

### Requirement: The missing seconds are black
The app SHALL show black frames for the time the device was gone, with each recorded stretch of
device video at its own time, because a frozen frame looks like a screen where nothing happened,
and an agent taking a frame there would treat it as what the device showed.

#### Scenario: Watching a take across a gap
- **GIVEN** a device take whose device was gone for a while in the middle
- **WHEN** the reviewer plays across that time
- **THEN** the video is black from the drop until the device's first frame after it returns
- **AND** the device's audio, when the take records it, stays in step with its video on both sides
- **PROOF** test: src-tauri/src/device_link.rs::tests::actual_device_segments_black_out_the_gaps
- **PROOF** desk: open

### Requirement: The reviewer hears the device go and come back
The app SHALL play a sound when a recording's device drops and another when it is recorded again,
and show in the recording dock that it is reconnecting, because a reviewer in a headset does not
look at the PC.

#### Scenario: The device drops and returns while recording
- **GIVEN** a take records a device
- **WHEN** the device drops off USB, then returns
- **THEN** the PC plays the connection-lost sound and the dock says it is reconnecting to the device
- **AND** when device video resumes, the PC plays the reconnected sound, the dock is as before and the live preview starts again
- **PROOF** test: src/workspace/RecordingDock.test.tsx::RecordingDock says it is reconnecting while the device is gone
- **PROOF** test: src/app/deviceLinkSounds.test.ts::device link sounds play once for each drop and each return
- **PROOF** test: src/App.test.tsx::local setup recovery and request races starts the preview again once a dropped device is recorded again
- **PROOF** test: scripts/verify-device-reconnect.cjs
- **PROOF** desk: open
- **PROOF** headset: open

### Requirement: An alarm sounds while the device video stays lost
The app SHALL, while a device take has had no device video for more than 3 s, sound an alarm on
the PC every 3 s, show a red banner over the preview that says since when the video is lost and
that the microphone still records, and flash the app's taskbar button, until device video resumes
or the reviewer dismisses it, because a reviewer in a headset does not look at the PC and would
otherwise record on without video until Stop.

#### Scenario: The device video is lost for longer than a moment
- **GIVEN** a take records a Quest 3 with a microphone
- **WHEN** its video is lost at 08:52 on the take's timer and is not back 3 s later
- **THEN** the PC sounds the alarm every 3 s, the app's taskbar button flashes, and a red banner over the preview reads "Quest 3 video lost since 08:52 · recording microphone only"
- **AND** once device video resumes, the alarm, the flash and the banner stop
- **PROOF** test: src/app/deviceVideoAlarm.test.ts::device video alarm sounds every 3 s from 3 s after the loss until the video is back
- **PROOF** test: src/workspace/DeviceVideoAlarm.test.tsx::DeviceVideoAlarm says since when the video is lost
- **PROOF** test: src/App.test.tsx::local setup recovery and request races alarms while a device's video stays lost and stops when it is back
- **PROOF** desk: open
- **PROOF** headset: open

#### Scenario: The reviewer dismisses the alarm
- **GIVEN** the alarm sounds for a device's lost video
- **WHEN** the reviewer clicks Dismiss on the banner
- **THEN** the alarm and the flash stop, and the banner stays until device video resumes
- **AND** a later loss in the same take alarms again
- **PROOF** test: src/app/deviceVideoAlarm.test.ts::device video alarm stays silent after Dismiss until the next loss
- **PROOF** test: src/App.test.tsx::local setup recovery and request races alarms while a device's video stays lost and stops when it is back
- **PROOF** desk: open

### Requirement: The session says how much device video is missing
The app SHALL keep a device take with gaps ready, not failed, and say in the session how many
seconds of device video are missing, because the review is usable and the reviewer needs to know
why part of it is black.

#### Scenario: Opening a session with a gap
- **GIVEN** a device take was recorded with the device gone for 12 seconds
- **WHEN** the reviewer opens the session
- **THEN** the session is ready and notes that 12 s of device video are missing
- **PROOF** test: src/workspace/SessionHeader.test.tsx::SessionHeader notes the device video a take is missing
- **PROOF** desk: open
