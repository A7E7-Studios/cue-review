---
title: State that a long picker list stays where it is scrolled
capabilities:
  - workspace/recording-dock
---
# State that a long picker list stays where it is scrolled

## Why

With more displays, windows and devices than fit beside the recording bar, the source picker's
list once snapped back to its top at every scroll, so the sources past the fold, an Android or
Quest device among them, could not be chosen. The owner met it choosing a display. The picker
already keeps its place, since it measures itself without releasing its height cap, but no
requirement said that it must and no unit test would notice it breaking again.

## What changes

- The recording dock's spec states that a source or microphone list taller than its room scrolls
  and stays where the reviewer scrolled it, through a resize of the window and a scroll of the
  page: scenario "Scrolling to the last source".
- A unit test guards it: it stands in for the browser, which returns a list to its top when its
  panel is measured without the cap, and fails on the picker as it was before that fix.
- The app itself does not change: this carries no product code.

## Review

At the desk, with more windows open than the source picker shows at once: scroll its list to the last
source. It stays there while the window is resized, and that source can be chosen.

## Settled questions

None: the requirement states what the picker already does.

## Calls for the owner

- **It is a requirement of its own**, beside "A picker's help stays in its choice's row", which
  says where the picker opens; this one says that it then stays where it is scrolled. The
  alternative, one more scenario there, would tie a long list's scrolling to the help. Reversing
  it is an edit to the spec.

## Out of scope

- The row the picker opens on and where its help sits: "A picker's help stays in its choice's row"
  in the same spec.
- How many sources the picker lists and their order: `capture/source-selection`.
