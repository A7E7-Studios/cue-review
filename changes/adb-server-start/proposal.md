---
title: List a connected device while adb starts its server
capabilities:
  - capture/device-discovery
---
# List a connected device while adb starts its server

## Why

The owner asked, "Why is the quest capture not working on the installed version?" The installed
0.3.0 showed "Android / Quest — waiting for device" while a Quest 3 was connected and authorized.
On the owner's PC, starting the ADB server takes 5.3–5.5 s, and the app killed `adb devices -l`
after 5 s, which ended the half-started server too. Every refresh started over, so the headset
appeared only when something else had already started an ADB server.

Once the start was allowed to finish, a second problem showed: the ADB server inherits the output
of whatever started it and outlives it, so a program reading `cue sources` through a pipe waited
until the server ended, that is, indefinitely.

## What changes

- Listing devices waits up to 30 s for `adb devices -l`, so a server start finishes and the device
  is listed: scenario "A device is connected before any ADB server runs".
- The app and `cue` keep their standard handles from the processes their children start, so the
  ADB server no longer holds `cue`'s output: scenario "An agent lists sources while no ADB server
  runs".

## Review

At the desk, with an authorized Quest or Android phone on USB and no ADB server running: the source
picker lists the device as available once the first listing ends, and it stays listed on refresh.
`cue sources` read through a pipe ends by itself, and the ADB server keeps running. Stopping the ADB
server ends any device recording, so do it only when none runs.

## Settled questions

- **Q1 Where to fix it**: in this session, on its own branch (the owner's "Fix it here"). Rejected:
  a separate session.

## Calls for the owner

- No separate start of the ADB server when the app launches, which was the fix first proposed: the
  app lists its sources as soon as it loads, so that first listing starts the server at the same
  moment, and a second client would only race it. Reversing it means an `adb start-server` call in
  the app's setup.
- 30 s, about five times the measured start, leaves room for slower PCs. An ADB that never answers
  now holds the whole source list, displays and windows included, for up to 30 s instead of 5 s,
  because one call lists them all; at launch the microphone list and Record wait for it too.
- `deps`, through which every tool of the app and of `cue` starts (`deps::command`, and the speech
  runtime's own start check), drops the inheritable flag of the process's own standard handles
  before the first tool starts, rather than each binary at
  start: one place covers both, and a test can run it. Children given the handles explicitly
  still get them.
- After a cold start, the first listing still takes as long as the server's start (about 5.3 s
  here) before any source appears, as it took 5 s before. Listing displays apart from devices
  would show them at once; that is left for a later change.

## Out of scope

- Why ADB's own start takes 5 s on this PC: unchanged with mDNS off and with the emulator scan
  narrowed, 4.5 s with libusb.
- The `emulator-5562 — offline` entry that another program listening on port 5563 produces.
- A device that drops off USB during a recording, which the change `device-capture-reconnect`
  handles.
- The source picker's help text drawn over the next source, which is its own change.
