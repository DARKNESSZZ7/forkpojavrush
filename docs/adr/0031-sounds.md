# 0031: Sounds

Date: 2026-12-29. Status: accepted. Extends 0010 (notifications).

## Context
The owner wants Hyperbox to feel warm, personal and crisp, and chose a set of four sounds. A mail app makes sound many times a day, so each one must be short, tell the person something, and be easy to turn off.

## Decision
- **Four sounds**, one set (`crates/desktop/data/sounds`): new mail, sent (a whoosh), not sent, and calendar. No sound for a click, an archive or navigation.
- **One switch**, Settings › General › Sounds, on by default.
- **Sent** plays when the person presses Send, not after the undo time: it answers the press. Send later is silent.
- **The others play with their notification**, so "Notify me about" decides for them too. New mail sounds when mail arrives, never when a notice changes because mail was read. In the active window, new mail and a failed send sound without a notification: the window shows them. The same mail sounds there as would notify, so mail from the person's own accounts is silent. A sign-in code sounds there only as other mail does. The app's own notices (sign in again, an update, still running) are silent.
- **At most one of these in 3 seconds**: a sync of several accounts sounds once.

### Who plays
- **Linux**: a notification service with the `sound` capability gets the file (`sound-file`; Hyperbox writes it to `sounds/` in its profile folder), so the service's Do Not Disturb applies. Other services get `suppress-sound`, and Hyperbox plays the sound itself through libpulse, unless the service says it is `Inhibited`.
- **macOS**: the notification names the file in the app bundle, and Focus applies. Sent plays through `NSSound`.
- **Windows**: a toast plays only system sounds for an app that is not from the Store. The toast is silent and Hyperbox plays the sound with `PlaySound`, not in Do Not Disturb, a full-screen app or a presentation.
- **A sound with no notification**: Hyperbox plays it itself, with the same Do Not Disturb checks on Linux and Windows. macOS does not tell an app without a special entitlement that Focus is on, so it sounds there.
- **Not Qt Multimedia**: its first sound loads FFmpeg and holds about 87 MB. libpulse loads at the first sound and is not a dependency: without it Hyperbox is silent.
- Only the app's `main` allows sound (`sound::allow`). Tests, captures and benchmarks are silent.

## Consequences
- A Linux service with no `sound` and no `Inhibited` (mako, swaync) does not tell when it is in Do Not Disturb, so Hyperbox sounds there also.
- The Flatpak portal takes no part in this: its notifications keep the desktop's own sound.
