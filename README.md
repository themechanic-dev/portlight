# Portlight

**Your computers' screens, wherever they are: from another computer, or from your phone. With Tailscale inside, and
Claude beside you.**

Portlight is a free, open-source remote desktop for Linux, Windows and Android. It works inside your own
[Tailscale](https://tailscale.com) network, your tailnet, so there is no Portlight server in between: your devices talk
to each other directly, or through a Tailscale relay when there is no direct way. Install the **agent** on each computer
you want to reach and the **app** where you sit, sign in with the same Tailscale account on both, and your computers
show up in a list, at home, at work or anywhere else in the world.

Claude can work through it too. Connect Claude Code or the Claude app, and Claude can look at your computers' screens,
click and type, run commands and move files, with switches for each computer that you set.

<p align="center">
  <img src="docs/images/list.webp" alt="The Portlight app: computers with the agent on cards with a small picture of their screens, and the virtual machines of a Proxmox server below them">
  <br>
  <em>Your computers on cards, and the virtual machines of a Proxmox server below them.</em>
</p>

| A desktop | A text console in the next tab |
|:---:|:---:|
| ![A Linux desktop open in Portlight, with a second computer in a tab beside it](docs/images/desktop-tab.webp) | ![A server's text console open in Portlight, running htop](docs/images/console-tab.webp) |
| Up to six computers open at once, each in a tab. | A server without a desktop shows its text console. |

## What it does

### Your computers, in one list

- Every computer of your tailnet that runs the agent, on a card with a small picture of its screen, its system and
  screens, whether the connection is direct or through a relay, and the agent's version.
- A computer that is off stays in the list, greyed, with what can wake it.
- Your other devices of the tailnet show at the bottom, by name.

### On a computer's screen

- Up to **four screens**, side by side, or one alone, larger.
- Mouse and keyboard, **full screen** with every key going to the computer, and Ctrl+Alt+Del.
- **Copy and paste** of text, both ways.
- The computer's **sound** on your device, and your **microphone** as the computer's (Linux computers).
- **Up to six computers open at once**, each in a tab.
- **Record** a screen to an MP4 video, with its sound.
- **Without anyone there**: the agent runs as a service, so you also get the lock screen, the sign-in screen after a
  restart, and on Windows the administrator questions (UAC). Nothing asks for permission on the other side.
- When a connection drops, it says why and connects again by itself.

### Files

- Drag files from your computer onto the remote screen, or **Send files**. On Android, **Share → Portlight** from any
  app.
- A **Files** panel to browse the remote computer's Home, Desktop, Downloads and Documents, and download from them.
- A file never goes over another of the same name: the new one becomes "name (1)".

### On your phone

- Your finger works **like a touchpad**, or as **direct touch**: tap, drag, right-click and scroll with two fingers,
  pinch to zoom.
- Your phone's keyboard with a row of the keys it lacks: Esc, Tab, Ctrl, Alt, Win, the arrows, F1–F12.
- On a phone held upright, the buttons gather in **one round button**, and open around it.
- From work to your computer at home, and straight to your virtual machines, over mobile data too.

### Computers without the agent

Through a **bridge**, any computer of the same network that runs the agent:

- **Proxmox**: every virtual machine and container of a Proxmox server in your list, with its console, **Start**,
  **Shut down**, **Restart** and **Stop**. The API token stays on the bridge.
- **Remote Desktop** to Windows Pro, with its sound and copy and paste, and **VNC**.
- **Wake-on-LAN**: send the wake-up to a computer of that network that is off (waking a real computer is not tested
  yet).

### Claude

On Linux and Windows, **Settings → Claude → Connect** adds Portlight to **Claude Code** and to the **Claude app**. Then
ask Claude, in your own words, to look at a computer of your tailnet or to do something on it.

- Each computer has five switches, **Screen**, **Control**, **Commands**, **Admin** and **Files**, each **Off**,
  **Ask** or **On**. A new computer starts with all of them on **Ask**.
- **Ask** opens a window with what Claude wants, on which computer, exactly what, and why: **Deny**, **Allow once**, or
  **Allow for 1 hour**.
- When Claude works on a screen, it opens in a tab, and you see Claude's own pointer move and click. **Stop** stops it.
- Claude's work can be recorded by itself, from its first step to a minute after its last.

### Your shortcuts, and new versions

- **Shortcuts** of your own (Win+R, a dictation key, any combination) pinned to the bar, the same on all your devices.
  They go through your tailnet, with no account and no server of ours.
- **Updates** come by themselves: the apps on Linux and Windows while they are closed, the agents when nobody is
  connected to them, and on Android a window that offers the new version. Every update is signed.

## Install

Download from [Releases](https://github.com/themechanic-dev/portlight/releases) or from
[themechanic.store/portlight](https://themechanic.store/portlight/).

**The app**, where you sit:

- **Linux** — `portlight_0.1.3_amd64.deb`:

  ```bash
  sudo apt install ./portlight_0.1.3_amd64.deb
  ```

  Or from the Snap Store: `sudo snap install portlight`. The agent is not there: take it from Releases, as below.
- **Windows** — run `Portlight-0.1.3-Setup.exe`. If Edge says the file isn't commonly downloaded: in its downloads,
  choose **···** → **Keep**, then the arrow next to **Delete** → **Keep anyway**. Windows may also warn ("Windows
  protected your PC"): choose **More info**, then **Run anyway**.
- **Android** — install `Portlight-0.1.3.apk` on your phone.

**The agent**, on each computer you want to reach:

- **Linux** — `portlight-agent_0.1.3_amd64.deb`:

  ```bash
  sudo apt install ./portlight-agent_0.1.3_amd64.deb
  ```

  At its end it shows a sign-in link and its QR code: open the link, or scan the code with your phone, and sign in with
  your Tailscale account. `sudo portlight-agent sign-in` shows it again.
- **Windows** — run `Portlight-Agent-0.1.3-Setup.exe` (Edge and Windows may warn first, as above). At its end it opens
  the sign-in page.

Then open the app, press **Sign in**, and sign in with the same Tailscale account. The **Help** inside the app has every
step, and a search.

## What you need

- **A Tailscale account**, the same one in the app and on your computers. Tailscale's free plan is enough.
- **The app:** Linux x64 (tested on Ubuntu 22.04 and 26.04 with GNOME; 0.1.0 also on Debian 12 with KDE on X11),
  Windows 11 24H2 or later, 64-bit (tested on 11 Pro and 11 Home), and Android 9 or later on phones with a 64-bit
  processor (tested on Android 9 and 16). There is no iPhone or Mac app. On Linux with X11 (KDE, for example), the
  Windows key stays on your own computer, even in full screen.
- **The agent:** Linux x64 with systemd (tested on Ubuntu 26.04 desktop; 0.1.0, whose agent code is the same, also on
  Ubuntu 22.04 desktop, Ubuntu 26.04 server and Debian 12), and Windows 11 24H2 or later, Home editions too (tested
  on 11 Pro and 11 Home).
- **Graphics on Linux:** the agent reads the screen through the kernel, so it also works at the lock screen and before
  anyone signs in. It is tested on virtual machines, and with 0.1.0 (the same agent code) on an NVIDIA card. Intel and
  AMD cards are not tested yet: if the picture looks wrong on one, please tell us.
- **Claude**, if you want it: Claude Code or the Claude app, on Linux or Windows.
- **Windows Smart App Control**, when it is on, does not let the installers run, as with other programs from small
  makers. On most computers it is off.

## Where your data goes

- Your screens, keys, sound and files go from device to device inside your tailnet, encrypted by Tailscale (WireGuard).
  There is no server of ours.
- A Proxmox token, or a Remote Desktop or VNC password, stays on the bridge that uses it, never in the app.
- Claude sees and does only what each computer's switches allow, and with **Ask** you see every request first.
- Updates come from themechanic.store, signed with our own key; a file that does not match its signature is not put in.

## Help

- In the app: **Help**, with every topic and a search, and **F1**.
- Questions, problems and ideas: [themechanic.store/help](https://themechanic.store/help/?project=portlight), or
  [Issues](https://github.com/themechanic-dev/portlight/issues).

## From the source

| Folder | What it is |
|---|---|
| `app/` | The app: Flutter, with native parts for Linux (GTK), Windows (Win32) and Android (Kotlin) |
| `crates/pl-agent/` | The agent: Rust (screen capture, H.264, RDP server, the bridge) |
| `crates/pl-client/` | The app's core: Rust (RDP client, H.264 decoding, files, Claude's MCP server) |
| `crates/pl-proto/`, `pl-audio/`, `pl-tailnet/`, `pl-update/` | What they share: messages, sound (Opus), the tailnet, signed updates |
| `go/pltsnet/` | Tailscale inside, as a library (tsnet) |
| `packaging/` | The Linux packages and the Windows installers |
| `scripts/` | `build.sh` and `package-deb.sh` (Linux), `build-android.sh`, `build-windows.ps1` |

## License

[MIT](LICENSE) — free, with the code of the whole app open for anyone to read, use and build on.
