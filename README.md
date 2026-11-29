# MiniLink

A small Windows app for living with a headless Mac mini: see whether it's up, watch its CPU, memory, disk and
network, use its screen, open a terminal, move files, and wake or restart it. It sits in the tray and notifies you
when the Mac goes offline or comes back.

Built with [Tauri 2](https://tauri.app): a Rust core (SSH via `russh`, a local VNC bridge, Bonjour discovery,
Wake-on-LAN, monitoring) and a plain-JS web UI (noVNC for the screen, xterm.js for the terminal). The installer
is about 4 MB.

## Install

Run `src-tauri/target/release/bundle/nsis/MiniLink_0.1.0_x64-setup.exe`. It installs for your user only; no admin
needed.

## Set up the Mac (once)

A brand-new Mac has to go through Apple's setup before anything can reach it over the network. Plug it into a TV or
monitor with HDMI and connect a keyboard and mouse for this part.

1. Finish Apple's setup: join your network (Ethernet is best) and create an account. Note the account name and
   password.
2. **System Settings → General → Sharing**: turn on **Screen Sharing** and **Remote Login**.
3. Click ⓘ next to Remote Login and turn on **Allow full disk access for remote users** (needed for Files).
4. Unplug the screen. In MiniLink, press **Scan**, pick the Mac, and sign in with that account.
5. On the Overview tab, press **Fix power settings** so the Mac never sleeps, wakes for network access, and
   restarts after a power cut.

Prefer the command line? Copy `mac/setup-mac.sh` to the Mac and run `bash setup-mac.sh` in Terminal.

Tips for a Mac with no screen:
- An HDMI "dummy plug" gives sharper, faster screen sharing.
- With FileVault on, a Mac that restarts after a power cut can sit at its unlock screen until someone types the
  password. Leave it off if you want the Mac to come back unattended.
- Turning on automatic login (Users & Groups) brings your apps back after a restart.

## What it does

| Tab | |
| --- | --- |
| Overview | Online status, uptime, CPU / memory / storage / network with history, busiest processes, an always-on health checklist with one-click fixes, power menu (display off, sleep, restart, shut down), Wake-on-LAN |
| Screen | macOS Screen Sharing in the window, or MiniLink Turbo (below) for smooth 60 fps. Fit-to-window, Ctrl acts as ⌘ (toggle), shortcut menu (Spotlight, ⌘Tab, Force Quit…), clipboard sync both ways, quality, full screen (F11) |
| Terminal | A real shell on the Mac. Ctrl+Shift+C / Ctrl+Shift+V copy and paste |
| Files | Browse the Mac, upload (button or drag and drop), download, rename, new folder, move to Trash |
| Settings | Start with Windows, keep running in the tray, notifications, saved login, forget this Mac, remote access, Turbo, virtual display |

### No monitor? Black screen

A Mac with nothing plugged into its display ports only has a placeholder screen (macOS lists it as a plain
"Display" with no connection type). Apple's own Screen Sharing app can draw on it, but other VNC viewers, MiniLink
included, see black. Two fixes:

- **HDMI dummy plug** (about $10): makes macOS think a monitor is attached. Reliable, works from boot.
- **MiniLink's virtual display** (experimental): Settings → Virtual display, or *Add a virtual display* on the
  black-screen hint. MiniLink installs `mac/virtual-display.js` as a LaunchAgent
  (`~/Library/LaunchAgents/app.minilink.virtualdisplay.plist`) that creates a virtual monitor through macOS's
  private `CGVirtualDisplay` API, the one BetterDisplay and DeskPad use, and makes it the main display. It runs only
  while you're logged in, so pair it with automatic login. Its log is at
  `~/Library/Logs/MiniLink/virtual-display.log`. Turn it off from the same card to remove it.

### Remote access: reach the Mac from anywhere

MiniLink has its own Tailscale-style link (`link/`, built on [iroh](https://www.iroh.computer)), so it reaches
the Mac from any network without opening ports on your router.

- Settings → **Remote access** → *Set up remote access*, once, from home. MiniLink builds the link's agent on the
  Mac (installing Rust for your account the first time, a few minutes), runs it as a LaunchAgent
  (`~/Library/LaunchAgents/app.minilink.link.plist`, log in `~/Library/Logs/MiniLink/link.log`), and pairs this
  device. After that, whenever the Mac isn't on the same network, MiniLink connects through the link instead:
  stats, terminal, files, Turbo and Screen Sharing all work, and the sidebar says *remote*.
- **Another device** (say a laptop at work): *Invite a device* creates a one-time invite, valid for a day. In
  MiniLink on the other device, choose *Away from the Mac? Join with an invite* on the setup screen and paste it.
- How it works: each device has a key pair. Connections are end-to-end encrypted QUIC, direct when both networks
  allow hole punching and through a relay when they don't (n0's free public relays, which are rate-limited; the
  nearest ones to Australia are in the US and Singapore, so relayed sessions have a few hundred ms of delay).
- What's exposed: the agent answers only paired devices, and only forwards to the Mac's own SSH (22) and Screen
  Sharing (5900), so the Mac login is still needed on top. Invite codes are 100 bits, stored hashed, single use,
  and wrong guesses pause pairing for an hour after 20 tries. Remove a device from the same card.
- macOS may ask whether `minilink-link` can *find devices on local networks*. Allowing it helps direct connections
  (it can use your router's port mapping); declining still works from other networks.
- Testing from home: `MINILINK_FORCE_REMOTE=1` makes MiniLink skip the local network, and
  `MINILINK_LINK_RELAY_ONLY=1` keeps the link on the relay.
- On a Mac, MiniLink's Screen tab can also open the Mac mini in **Apple's Screen Sharing app**, through the same
  connection. Apple's app gets Screen Sharing's best picture formats.

### Turbo: a fast screen

Screen Sharing gives non-Apple viewers only its old picture formats, so it tops out around 20 fps over Wi-Fi.
Turbo works the way Parsec and RustDesk do: a small helper app on the Mac (`mac/turbo/main.swift`) captures the
screen with ScreenCaptureKit, encodes it as hardware H.264 in low-latency mode, and applies the mouse and keyboard
input MiniLink sends back. MiniLink decodes the video with WebCodecs (hardware decoding on the PC).

- Turn on the **Turbo** toggle in the Screen tab. The first time, MiniLink builds the helper on the Mac with
  Apple's Command Line Tools (about 30 seconds), installs it as `~/Applications/MiniLink Turbo.app`, and runs it
  with a LaunchAgent (`~/Library/LaunchAgents/app.minilink.turbo.plist`) while you're logged in.
- macOS then asks to let **MiniLink Turbo** record the screen. Approve it in System Settings → Privacy & Security →
  Screen & System Audio Recording, and turn it on under Device Control and Data Access too (called Accessibility on
  older macOS; for the mouse and keyboard). Switch Turbo off for a moment to do this through Screen Sharing, then
  press *Restart Turbo*.
- The helper listens only on the Mac's 127.0.0.1:47800. MiniLink reaches it through its SSH connection, so the
  stream is encrypted and needs your login. It's signed with the hardened runtime, so nothing can inject into it
  to borrow its permissions.
- Flow control: a round trip's worth of frames plus about 150 ms may be unacknowledged, so Wi-Fi's latency spikes
  don't stall the stream; past that the Mac skips to the newest picture, so a slow link lowers the frame rate
  instead of adding delay. A still screen is re-sent twice to sharpen it.
- Adaptive bitrate: the Mac watches how late acknowledgements come back. A queue building up (delay that never drops
  back to the round trip) cuts the bitrate by a quarter; a clear link raises it a tenth at a time, up to the preset.
  Random Wi-Fi jitter is ignored, so it doesn't cost sharpness.
- Smoothing: the viewer shows each picture on the screen's refresh at the pace the Mac captured it, delayed by just
  enough to hide how unevenly the network delivers frames (the 97th percentile of recent lateness, up to 90 ms). On
  Ethernet or clean Wi-Fi that's a few milliseconds. Hover over the fps figure to see it, the bitrate and the round trip.
- Quality presets: Data saver (30 fps, up to 5 Mbps, 1280 wide), Balanced (60 fps, up to 24 Mbps, captured at the
  window's own pixel width and refitted when you resize it), Sharpest (60 fps, up to 45 Mbps, the Mac's full
  resolution). A still desktop uses almost nothing.
- Signing: the helper is signed with a certificate made once on the Mac (in its own keychain next to the helper's
  source), so macOS keeps its permissions when an update rebuilds it. Only a change of signer clears them. A
  MiniLink with an older helper leaves a newer one in place rather than swapping it back. Settings → MiniLink Turbo
  shows its state and log, and removes it.
- Wi-Fi: Macs step their Wi-Fi away about twice a second for AWDL (AirDrop, Handoff, Universal Control), which shows
  up as frames arriving in bursts. Settings → MiniLink Turbo → **Pause AirDrop while streaming** stops that: when a
  stream opens, MiniLink uses your Mac password to start a small root task that keeps `awdl0` down while a Turbo
  viewer is connected, then brings it back up and exits about six seconds after the last one leaves (or right away
  when you switch the setting off). An Ethernet cable on the Mac avoids the problem altogether.
- A Turbo stream closes once the Screen tab has been out of sight (another tab, or the window hidden) for 30
  seconds, so the Mac isn't encoding a picture nobody sees, and reopens when you come back.

#### Turbo Ultra: the whole screen becomes the Mac

Press **Ultra** in the Screen tab, or **Ctrl+Alt+Enter** from anywhere in Windows (if another app owns that,
MiniLink falls back to Ctrl+Alt+Shift+Enter, then Ctrl+Alt+U; hover over the button to see which). The same
shortcut brings Windows back.

- MiniLink goes full screen with nothing around the picture.
- The Mac's display switches to a mode the size of this screen: Retina when Windows scales its own (on a
  2560×1600 screen at 150%, it looks like 1707×1067 and is drawn at 3414×2134), so everything looks the same size
  as on Windows. It's streamed at exactly the screen's pixels, at 120 fps when the screen refreshes at 100 Hz or
  faster (up to 2560×1600), otherwise 60. Leaving Ultra, or disconnecting, puts the Mac's display mode back.
- The first time, MiniLink restarts its virtual display once to add that mode
  (`virtual-display.js <w> <h> <ultraW> <ultraH>`); a Mac with a real or dummy monitor uses whatever modes it has.
- Every key goes to the Mac, the Windows key, Alt+Tab and Alt+F4 included, through a low-level keyboard hook that
  only runs while Ultra is on and MiniLink is in front (`src-tauri/src/ultra.rs`), so the Windows key does nothing
  on the PC. It's ⌘ on the Mac; with "Ctrl = ⌘" on, so is Ctrl. Ctrl+Alt+Delete and Windows+L still go to
  Windows.
- One cursor, with no delay: the Mac leaves its cursor out of the video and sends its shape (arrow, I-beam,
  resize…) whenever it changes, and MiniLink shows that shape as the PC's own pointer.
- MiniLink stays above the Windows taskbar while in Ultra, so the Mac's Dock is never covered.

Security notes: the password is stored in Windows Credential Manager (only if you tick "Remember"). The Mac's SSH
host key is pinned on first connect and you're warned if it changes. The screen bridge listens only on 127.0.0.1
behind a random per-launch token. Sudo passwords are sent over the encrypted SSH channel on stdin, never on a
command line.

## Develop

Needs Node 20+, Rust (MSVC toolchain), and WebView2 (built into Windows 11).

```bash
npm install
npm run build          # release build + installer
npx tauri build --debug --no-bundle   # quick debug build
npm test               # Rust unit tests (stats parser, MAC parsing)
```

Layout:
- `src-tauri/src/lib.rs`: app state, background monitor, tray, all commands
- `src-tauri/src/ssh.rs`: SSH connect/auth, exec, sudo, shell, SFTP
- `src-tauri/src/stats.rs`: the stats script that runs on the Mac, and its parser
- `src-tauri/src/vnc.rs`: WebSocket ↔ TCP bridge for noVNC
- `src-tauri/src/turbo.rs`: builds and controls the Turbo helper on the Mac, and its WebSocket ↔ SSH-tunnel bridge
- `mac/turbo/main.swift`: the Turbo helper (capture, encoder, input); its header documents the wire format
- `link/`: the remote-access link: the agent that runs on the Mac, pairing, and the client MiniLink uses
- `src-tauri/src/remote.rs`: sets up the link's agent on the Mac and holds this device's end
- `src-tauri/src/net.rs`: name resolution, port probes, Wake-on-LAN, Bonjour discovery
- `src/`: the UI (one module per tab)
- `mac/setup-mac.sh`: optional Mac-side setup script
