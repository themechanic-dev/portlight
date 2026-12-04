Portlight shows you the screens of your computers, wherever they are, and lets you work on them: from another computer, or from your phone.

## How it reaches your computers
Portlight works inside your **tailnet**: your own private network from Tailscale, made of your own devices. There is no Portlight server in between. This app talks to your computers directly, or through a Tailscale relay when there is no direct way.
- This app is one device of your tailnet.
- Each computer you want to reach runs the **Portlight agent**, another device of your tailnet. See [Add a computer](add-a-computer).
- A computer without the agent can be reached too, through a computer of its network that has it. See [Computers without the agent](without-the-agent).

## Your tailnet
The first time, the Computers page says **Sign in to your tailnet**.
1. Press :sign_in: **Sign in**. Your browser opens Tailscale's page.
2. Sign in with your Tailscale account, or make one there.
3. Come back to Portlight: it joins your tailnet, and your computers show up.

> Use the same Tailscale account in this app and on your computers: they see each other only inside one tailnet.

To leave your tailnet: :settings: Settings → Tailnet → :sign_out: **Sign out**. The computers open here close first. You can sign in again at any time.

Before you remove this app, sign out: otherwise it stays in your tailnet, offline. On Windows, removing Portlight in Settings → Apps asks whether to take it out of your tailnet too.

## The list of computers
:computers: **Computers** shows every computer of your tailnet that runs the agent, each on a card:
- a small picture of its screen, renewed about every 15 seconds while you look at the list;
- its system, and its screens;
- :direct: a direct connection, or :relay: one through a Tailscale relay (slower);
- the agent's version, and **Update now** when a newer one is ready.

Press :connect: **Connect**, or anywhere on the card. A computer open already says :show: **Show** instead.

A computer that is off stays in the list, greyed, with when it was last on and what can wake it: :start: **Start** for a Proxmox guest, or :wake: **Wake** through [Wake-on-LAN](without-the-agent#wake-on-lan).

:refresh: looks for your computers again. Other devices of your tailnet (phones, servers without the agent) show at the bottom, by name.

## This help
- :help: **Help**, at the side (on a phone, at the bottom), has every topic and a search.
- A :help: next to a part of the app opens its topic at once.
- On a keyboard, **F1** opens the help of where you are. On a computer's screen, once connected, F1 goes to that computer, as every key does: use :help: in its bar there.
