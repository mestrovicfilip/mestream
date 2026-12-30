# Changelog

## Unreleased

- **Mestream for LG TVs** (webOS): plays an Xbox or a Windows PC on the TV,
  with sign-in, source choice and settings menu driven by the remote. Tested
  on an LG OLED C5. A guided script installs it from a Windows PC.
- **Mestream Host**: sends a Windows PC's screen and sound to the TV, up to
  1080p at 60 fps. The sound plays either on the TV or on the PC, never on
  both. The TV can restart the PC's Wi-Fi if that is allowed on the PC.
- Lost video packets are asked for again at once. A lost packet used to freeze
  the picture until the console had sent a complete new one: with 1 % of
  packets lost, a test showed 9 pictures a second before and 60 now.
- Sound no longer wavers in pitch when it catches up after a hiccup.

## 0.2.0

The first public release.

- Guided first run: sign in with a code or QR code, choose a console if the
  account has several, and plain instructions when no console is set up.
- Settings menu with four tabs (Picture, Stream, Device, Console) and a short
  explanation under every setting.
- Everything on screen works by touch, controller, keyboard and mouse.
- 720p or 1080p at 60 fps, hardware-decoded, with Mestream's own scaling and
  sharpening.
- Sound that keeps only the reserve the network needs (typically about 20 ms),
  and carries on by itself when the output device changes.
- Reconnects on its own after the stream drops or the device wakes from sleep.
- Failure screen with *Try again*, *Copy error* and, when it would help,
  *Restart console*.

Tested on the ASUS ROG Xbox Ally X with an Xbox Series S.
