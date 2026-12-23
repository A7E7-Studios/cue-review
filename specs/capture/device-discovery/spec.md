---
title: Device discovery
review: unreviewed
code:
  - src-tauri/src/capture.rs
  - src-tauri/src/deps.rs
---
# Device discovery

## Summary

The source picker lists the Android phones and Quest headsets connected over USB with USB debugging
on, so you can record one. You meet it whenever you choose what to record, also when listing has to
start the Android Debug Bridge first.

## Requirements

### Requirement: A connected device is listed while adb starts
The app SHALL list a connected, authorized Android or Quest device even when listing has to start
the Android Debug Bridge (ADB) server first, because that start can take several seconds and a
listing that gave up on it would show the device as missing on every refresh.

#### Scenario: A device is connected before any ADB server runs
- **GIVEN** an authorized Android phone or Quest headset is connected over USB
- **AND** no ADB server is running
- **WHEN** the app lists its capture sources
- **THEN** the device is listed as available
- **AND** the ADB server is still running for the next refresh
- **PROOF** test: src-tauri/src/capture.rs::tests::lists_a_device_while_adb_starts_its_server
- **PROOF** test: src-tauri/src/capture.rs::tests::actual_device_is_listed_while_adb_starts_its_server

### Requirement: The ADB server does not hold the output of `cue`
The app and `cue` SHALL keep the ADB server they start from holding their standard output, because
the server keeps running after them, and an agent reading `cue sources` would otherwise wait for
its output until the server ended.

#### Scenario: An agent lists sources while no ADB server runs
- **GIVEN** no ADB server is running
- **WHEN** an agent runs `cue sources` and reads its output through a pipe
- **THEN** the output ends when `cue sources` ends
- **AND** the ADB server it started keeps running
- **PROOF** test: src-tauri/src/deps.rs::tests::a_process_a_tool_starts_does_not_hold_our_output_open
