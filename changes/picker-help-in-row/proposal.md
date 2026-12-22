---
title: Keep a picker's help in its choice's row
capabilities:
  - workspace/recording-dock
---
# Keep a picker's help in its choice's row

## Why

On Windows with the installed 0.3.0, the owner opened the source picker with "Android / Quest —
waiting for device" chosen. Its help ("Connect a USB device, enable USB debugging, …") ran straight
into the next source, "HD Pro Webcam C920", and hid its name, so the help seemed to lie on top of the
webcam. The help was a paragraph under the scrolling list. The list's lower edge cut a row in half
right above it, with nothing between them.

A second fault made it worse: each time the picker placed itself, it let its list grow to measure
it, which scrolled the list back to the top. In a 900×650 window the picker opened with the chosen
row below the list's edge, and a scroll with the mouse wheel snapped straight back, so the list
could not be scrolled at all.

- Evidence: the owner's screenshot of 0.3.0, the help lying over the webcam's name; the same picker
  rendered in Storybook before this change, at 520×320 dark, where the help reads as the webcam's,
  and at 900×650, where the chosen row is out of view.

## What changes

- The chosen source's help is drawn inside its own row, under its name and "Unavailable", and is
  that row's accessible description: scenario "Opening the picker on a source that waits for a
  device". Nothing is drawn between the list and the checkbox under it any more, so a row the list
  cuts off meets the checkbox's divider, never help text.
- The picker opens with the chosen row in view, and a scroll stays where the reviewer puts it: the
  picker measures its full height without releasing its cap.
- The microphone picker's help for a microphone that is gone moves into the row "Previously
  selected microphone · unavailable" the same way: scenario "Opening the picker on a microphone that
  is gone".
- The row's check stays beside the name rather than halfway down the help.

## Review

At the desk, with no Android device connected: choose "Android / Quest — waiting for device" and
open the source picker, at 900×650, at 640×480 and in the 520×320 compact window in the dark theme.
The help sits in that source's own row, which is in view, the next source's name is readable, and
the list scrolls with the wheel and stays. The microphone picker does the same for a microphone that
is gone.

## Settled questions

- **Q1 Where the help goes**: in the chosen option's own row, so it scrolls with the list and
  belongs visibly to its source. Rejected: keeping the paragraph under the list with a divider
  above it, which still shows a half-cut row and leaves the help apart from its source.
- **Q2 Which help shows**: the chosen source's only, as before. Rejected: every unavailable
  source's, which would make a long list longer.

## Calls for the owner

- **The microphone picker changes too.** It had the same layout and the same risk with many
  microphones. Leaving it as it was costs nothing but keeps the fault there.
- **The scroll fix comes with this change.** Without it the help, now in the chosen row, could open
  out of view. It changes how the picker measures itself, not where it opens.
- **Every source option now carries its name explicitly**, so the help is its description rather
  than part of its name. The names are unchanged, `NAMES` included.

## Out of scope

- Why the installed 0.3.0 lists no connected, authorized Quest 3 at all (adb lists it): the backend's
  device detection, a separate change.
