---
title: Device discovery
code:
  - src-tauri/src/capture.rs
---
# Device discovery

## Purpose

The source picker lists the Android phones and Quest headsets connected over USB with USB debugging
on, so a reviewer can record one.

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
- **PROOF** desk: open
