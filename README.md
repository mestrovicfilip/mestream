# Mestream

[![CI](https://github.com/mestrovicfilip/mestream/actions/workflows/ci.yml/badge.svg)](https://github.com/mestrovicfilip/mestream/actions/workflows/ci.yml)
[![Latest release](https://img.shields.io/github/v/release/mestrovicfilip/mestream)](https://github.com/mestrovicfilip/mestream/releases/latest)

A small, fast game streaming app for your home network, built for the least
delay the hardware allows. It has three parts:

| | Runs on | What it does |
|---|---|---|
| **Mestream** | Windows handhelds and PCs | plays your own Xbox console on the device |
| **Mestream for TV** | LG TVs (webOS) | plays your Xbox, or a Windows PC, on the TV |
| **Mestream Host** | the Windows PC | sends that PC's screen and sound to the TV |

![The settings panel open over the stream](assets/screenshots/settings-picture.png)

Built for and tested on the **ASUS ROG Xbox Ally X**, an **LG OLED C5** and an
**Xbox Series S**. It should run on the other ROG Ally models and on any
Windows 11 PC with an Xbox-compatible controller, and may run on other recent
LG TVs, but those have not been tested.

> **New since 0.2.0.** The TV app and Mestream Host are not part of the latest
> release yet. Until the next one, [build them yourself](#build-it-yourself)
> from the `develop` branch.

> **Unofficial.** Mestream is not made by, endorsed by, or affiliated with
> Microsoft, Xbox, ASUS or LG. It talks to the same undocumented services the
> official remote play clients use; they can change or stop working at any
> time. Use it with your own account and console, at your own risk.

## What it does

- 720p or 1080p at 60 fps, hardware-decoded, typically 2–3 ms from the moment
  a picture arrives to the moment it is on screen
- its own scaling and sharpening, with sharpness, saturation and contrast
  adjustable while you play
- lost video packets are asked for again at once, so a weak moment on the
  Wi-Fi does not freeze the picture
- controller input sent the moment it happens, vibration included
- sound that waits only as long as the network requires, typically about 20 ms
- reconnects by itself after the stream drops or the device wakes from sleep
- everything on screen works by touch, controller, keyboard and mouse

| Signing in | Choosing a console |
|---|---|
| ![Sign-in screen with a code and a QR code](assets/screenshots/sign-in.png) | ![List of consoles to choose from](assets/screenshots/choose-console.png) |

| Stream settings | Device settings | Console actions |
|---|---|---|
| ![Resolution, bitrate, display sync and smoothing](assets/screenshots/settings-stream.png) | ![Volume, vibration and statistics](assets/screenshots/settings-device.png) | ![Switch console, restart console, sign out](assets/screenshots/settings-console.png) |

That is the Windows version. The TV version shows the picture as the TV's own
decoder does and is worked with the remote; see [On an LG TV](#on-an-lg-tv).

## Before you start

On the console:

1. **Settings > Devices & connections > Remote features**: turn on *Enable
   remote features*.
2. **Settings > General > Power options**: choose *Sleep*, so the console can
   be woken up remotely.
3. Sign in on the console with the Microsoft account you will use in Mestream.

On the device: Windows 11 (64-bit; Windows 10 may work but is untested) and a
controller Windows sees as an Xbox controller. The built-in controls of the ROG Ally family qualify.

## Install

Download the latest zip from the
[Releases page](https://github.com/mestrovicfilip/mestream/releases/latest), unpack it
anywhere, and run
`mestream.exe`. Windows SmartScreen will warn about an unknown publisher,
because the program is not code-signed: choose *More info > Run anyway*, or
build it yourself (below).

## First run

Mestream opens full screen and walks you through it:

1. **Sign in.** It shows a code and a QR code. Open `microsoft.com/link` on
   your phone or computer, enter the code and approve. Mestream never sees
   your password; it stores only a sign-in token, encrypted for your Windows
   user.
2. **Choose a console**, if the account has more than one.
3. It connects, and you are playing.

Next time it goes straight to the stream.

## Controls

| Action | Touch / mouse | Controller | Keyboard |
| --- | --- | --- | --- |
| Open the settings menu | tap the picture | hold both sticks down | Esc |
| Move in the menu | tap | d-pad or left stick | arrow keys |
| Switch tab | tap the tab | LB / RB | Tab, Page Up / Down |
| Choose | tap | A | Enter |
| Close the menu | tap ✕ or the picture | B | Esc |
| Xbox button | – | View + Menu together | – |

Windows keeps the real Xbox button for itself, which is why View + Menu
stands in for it.

## Settings

In the Windows version:

| Tab | Setting | Notes |
| --- | --- | --- |
| Picture | Sharpness, saturation, contrast | applied at once |
| Stream | Resolution | 720p (default) or 1080p; reconnects when the menu closes |
| | Bitrate limit | 2–40 Mbit/s; reconnects when the menu closes |
| | Display sync | V-Sync (no tearing) or Low latency (may tear without VRR) |
| | Smoothing | the most delay Mestream may add to even out network jitter |
| Device | Volume, vibration, statistics | statistics show fps, bitrate and delay |
| Console | Switch console, restart console, sign out | |

Settings are kept in `%USERPROFILE%\.mestream\settings.json`.

## On an LG TV

The TV shows an Xbox, or a Windows PC that runs Mestream Host. Pictures go
straight to the TV's own video decoder.

**Controller.** The TV app does not pass a controller on. Connect it to the
machine that runs the game: to the Xbox itself, or to the PC. That works from
another room as far as the controller's own radio reaches.

**Install.** From a Windows PC on the same network, open *Terminal* and run:

```powershell
irm https://raw.githubusercontent.com/mestrovicfilip/mestream/main/webos/install.ps1 | iex
```

It downloads the latest release, tells you what to turn on, finds the TV and
installs the app. *Install on TV* in the release zip does the same. The script
is [here](webos/install.ps1) if you want to read it first.

LG's store does not carry Mestream, so the TV has to be in *Developer Mode*.
That needs a free LG developer account; the script explains the steps. The
mode runs out after a while and the TV then removes the app, so extend it now
and then in the *Developer Mode* app.

On a Mac or Linux, or to do it by hand: put the TV in Developer Mode and
install the `.ipk` file from the release with
[webOS Dev Manager](https://github.com/webosbrew/dev-manager-desktop).

**Use.** Choose Xbox or a PC with the remote. For the Xbox you sign in with a
code, as on Windows. While something is playing, **OK** or **Back** opens the
menu, the arrows move in it, and the red and green buttons switch tabs. The
menu has resolution, bitrate, smoothing, volume and statistics, and a *Source*
tab to switch between machines.

A TV on 5 GHz Wi-Fi and a console on a cable work well. On 2.4 GHz expect
stutter.

## Mestream Host: a PC on the TV

Mestream Host sends the PC's screen (up to 1080p at 60 fps) and its sound to
Mestream on the TV.

1. On the PC run `mestream host`, or *Mestream Host* from the release zip. If
   Windows Firewall asks, allow it on private networks.
2. An icon appears beside the clock. Nothing is captured until a TV asks.
3. On the TV, choose the PC from the list.

- **Sound on this TV** (*Device* tab): when on, the sound plays on the TV and
  the PC is muted; when off, it stays on the PC and its headphones.
- **Restart the PC's Wi-Fi** (*Source* tab): some Wi-Fi cards get into a state
  where the picture keeps stuttering until they are restarted. This does it
  from the sofa. It has to be allowed on the PC once, from the icon's menu,
  because it needs administrator rights.

Encoding uses AMD's own interface where there is one, and Windows' general
one elsewhere. Only AMD has been tested.

> **There is no password, and the stream is not encrypted.** Anyone on the
> same network can watch the PC's screen and hear its sound while Mestream
> Host is running. It answers only to addresses of a home network, and only on
> the network the first TV connected from; other networks are refused until
> you allow them from the icon's menu. Run it only on a network where you
> trust everyone, and stop it when you are done.

## If something goes wrong

The failure screen says what happened and offers *Try again*, *Copy error*
(a report you can paste into an issue) and, when it would help, *Restart
console*.

- **"The Xbox service cannot reach the console"**: the console is fully shut
  down, offline, or its link to the Xbox service is stuck. Restart the console.
- **No console found**: remote features are off, or the console is signed in
  to a different account.
- **Stutter**: lower the bitrate, use a wired connection for the console, and
  turn on *Statistics* to see what the network is doing. If a PC is the
  source, try *Restart the PC's Wi-Fi*.
- **The TV does not find the PC**: Mestream Host is not running, the firewall
  blocks it, or the two are on different networks (a guest Wi-Fi, for one).
- **The PC turns the TV down**: another TV is watching, or the PC is on a
  network it does not know as home. Click the icon beside the clock and choose
  *Use this network as home*.

From a terminal, `mestream diagnose` prints what the Xbox service knows about
your consoles, and `mestream help` lists every command.

## Build it yourself

You need [Rust](https://rustup.rs) with the MSVC toolchain (the right version
is picked up from `rust-toolchain.toml`), and
[CMake](https://cmake.org/download/) on your `PATH` (it builds the Opus audio
decoder). The Visual Studio Build Tools include CMake as the optional
"C++ CMake tools" component; `assets\package.ps1` finds that copy by itself.

```powershell
cargo build --release
```

```powershell
cargo test
```

The program is `target\release\mestream.exe`. `assets\package.ps1` builds it
and makes the release zip; `assets\make-shortcut.ps1` puts a shortcut on the
desktop, and one for Mestream Host.

### For the TV

The TV app is built on Linux, or on Windows inside
[WSL](https://learn.microsoft.com/windows/wsl/install). You need Rust, a C
compiler, CMake, curl, rsync (for WSL) and npm; the script fetches LG's
packaging tool and the webOS toolchain itself.

```sh
./webos/build.sh
```

From Windows:

```powershell
wsl -d Ubuntu -u root -- bash /mnt/c/path/to/mestream/webos/scripts/wsl-build.sh
```

The result is `webos/dist/com.mestapps.mestream_<version>_arm.ipk`.
To put it on the TV:

```powershell
powershell -ExecutionPolicy Bypass -File webos\install.ps1 -Package (Get-Item webos\dist\*.ipk)
```

## Contributing

Work happens on `develop`; `main` always holds the latest release. Send pull
requests against `develop`. A release is made by merging `develop` into
`main` and tagging the result (`v1.2.3`): the tag builds and publishes it.

## Translating

All on-screen text lives in `src/text/en.rs`. To add a language, copy that
file, translate the right-hand sides and register it in `src/text/mod.rs`.

## What is stored and sent

- `%USERPROFILE%\.mestream\auth.bin`: the Microsoft sign-in token, encrypted
  with Windows DPAPI so only your Windows user on this machine can read it.
- `settings.json` and, while a stream is open, `session.json` in the same folder.
- On the TV the same files are in `/media/developer/temp/mestream`, with a log
  of the last run. webOS offers a Developer Mode app no protected storage, so
  **the sign-in token is not encrypted there**: other programs installed on
  the TV could read it. Sign out before giving the TV away.
- Mestream talks only to Microsoft and Xbox services, your console and, if you
  use it, your own PC. There is no telemetry.
- Allowing the TV to restart the Wi-Fi creates a scheduled task named
  *Mestream restart Wi-Fi*. Forbidding it removes the task.

`mestream logout`, or *Sign out* in the menu, removes the sign-in.

## Author

Made by Filip Meštrović of [MestApps](https://www.mestapps.com).

## Thanks

The remote play protocol was understood with the help of open-source projects
that came first, in particular
[Greenlight](https://github.com/unknownskl/greenlight),
[xal-node](https://github.com/unknownskl/xal-node) and
[XStreaming](https://github.com/Geocld/XStreaming).

LG does not document its video decoder. How to use it was learned from
[moonlight-tv](https://github.com/mariotaku/moonlight-tv) and punktfunk, and
the TV version is built with the
[webOS toolchain](https://github.com/openlgtv/buildroot-nc4) of the openlgtv
project.

## Licence

Copyright © 2026 Filip Meštrović, [MestApps](https://www.mestapps.com).

Mestream is free software under the GNU Affero General Public License,
version 3: you may use, change and share it, and anything you distribute that
is built on it must be shared under the same licence. See [LICENSE](LICENSE).
It comes with no warranty.
