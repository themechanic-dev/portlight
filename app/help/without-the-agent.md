Some computers do not run the agent: the virtual machines of a Proxmox server, a Windows PC with Remote Desktop, a computer with a VNC server. Portlight reaches them through a **bridge**: any computer of the same network that runs the agent. The bridge connects to them inside your network, and sends you their screen as it sends its own.

The buttons to add them are at the bottom of the list, once a computer with the agent is on.

## Proxmox
:add: **Add a Proxmox server**:
1. **Through**: the computer of its network that reaches it for you.
2. **Address**: the server's address in your network, such as `192.168.0.10` or `pve.lan`. Then **Next**.
3. **Its certificate**: check its fingerprint against the server's own page (Datacenter → the node → System → Certificates → pve-ssl.pem → Fingerprint). If they are the same, tick **It is the same**.
4. **Its API token**: make one in Proxmox (Datacenter → Permissions → API Tokens → Add). Then give it a permission (Datacenter → Permissions → Add → API Token Permission) on `/vms`, with a role that has VM.Audit, VM.Console and VM.PowerMgmt (PVEVMUser has them). Give its **Token ID** and **Secret**, and **Add**.

The token stays on the bridge, never in this app.

Its guests show in the list, under the server's own title, such as **Proxmox · pve**:
- :console: **Console**: the guest's screen, as Proxmox shows it, also while it starts or has no network. Keys and mouse; no sound.
- :start: **Start** a guest that is off.
- :more: **Shut down**, **Restart**, or **Stop** at once (like pulling the plug: what is not saved is lost).

A guest that runs the agent shows once, on its own card, with **Console** next to **Connect**.

:more: next to the server's name → :forget: **Forget this server** takes it out of the list.

## Remote Desktop and VNC
:add: **Add a computer without the agent**, then **Remote Desktop** or **VNC**:
- **Through**: the computer of its network that reaches it for you.
- **Address**: such as `192.168.0.20` or `office-pc.lan`. For VNC, a port after a colon when it is not 5900: `192.168.0.20:5901`.

Remote Desktop:
- **Its certificate**: what the computer showed. Tick **It is my computer**. From then on the bridge takes only this one, and says so if it ever changes.
- **Its sign-in**: the user name and password of the computer itself, and its domain if it has one. Windows needs Remote Desktop on: Settings → System → Remote Desktop (Pro editions).
- You get its picture, keys, mouse, its sound, and copy and paste of text. Its desktop is the size of your screen when you connect.

VNC:
- **Its VNC password**: the one set in the computer's VNC server; empty if it has none.
- You get its picture, keys, mouse, and copy and paste of text. No sound.
- Inside your network VNC sends the screen without encryption; from the bridge to you it goes through your tailnet.

The passwords stay on the bridge, never in this app. :more: on a computer's card → :forget: **Forget this computer** takes it out of the list; the computer itself stays as it is.

## Wake-on-LAN
A computer of your tailnet that is off shows :wake: **Wake** when a bridge of its network is on. The bridge sends the wake-up inside that network, and the computer shows in the list once it is on. Waking a real computer is not tested yet: if one does not wake with everything below on, please tell us.
- The computer must have been on with the agent once, so its network card is known.
- Wake-on-LAN must be on in the computer itself (its firmware settings, and its network card).

## Connect by address
**Connect by address**, under the list, reaches a computer with the agent by its tailnet name, such as `tailnet:office-pc:3389`. `tcp:` and an address reach an agent started for tests on your own network.
