A computer shows up in Portlight once it runs the **Portlight agent** and is in your tailnet. The agent has Tailscale inside it: there is nothing else to install.

It is a file of its own, on Portlight's page on GitHub, under **Assets**:
- Linux: **portlight-agent_….deb**
- Windows: **Portlight-Agent-…-Setup.exe**

[Get the agent](https://github.com/themechanic-dev/portlight/releases/latest)

It goes on the computer you want to reach. To get it from there, open `github.com/themechanic-dev/portlight/releases/latest` on that computer.

## Linux
Install the package, for example:

`sudo apt install ./portlight-agent_….deb`

At its end it shows a sign-in link and its QR code. Open the link, or scan the code with your phone, and sign in with your Tailscale account. The computer joins your tailnet and shows up in the list.

The link again, at any time:

`sudo portlight-agent sign-in`

When the computer is in your tailnet already, it says so, with its name.

> The agent runs as a service, from the computer's start.

## Windows
1. Run **Portlight-Agent-…-Setup.exe**. Windows may warn first ("Windows protected your PC"): choose **More info**, then **Run anyway**.
2. At its end the installer shows the sign-in link: **Open the sign-in page**, and sign in with your Tailscale account.

The agent is a Windows service, "Portlight agent", running from the computer's start. It shows you the sign-in screen, the lock screen and the administrator questions (UAC) too. It works on the Home editions of Windows as well.

> With **Smart App Control** on (Windows Security → App & browser control), Windows does not let the installer or the agent run, as with other programs from small makers. On most computers it is off.

The link again, at any time: in a terminal opened as administrator, in `C:\Program Files\Portlight Agent`:

`portlight-agent sign-in`

## Taking a computer out
- Linux: `sudo portlight-agent sign-out` takes it out of your tailnet. `sudo apt remove portlight-agent` removes the agent; without the sign-out first, the computer stays in your tailnet, off.
- Windows: remove "Portlight agent" in Settings → Apps. It asks whether to take the computer out of your tailnet too.

## Updates
The agents update themselves: see [Updates](sync-and-updates#updates).
