## A computer is not in the list
- Is it on? A computer that is off shows greyed, with when it was last on.
- Does it run the agent, signed in to the same tailnet as this app? On Linux, `sudo portlight-agent sign-in` says so, or gives the link. On Windows, the "Portlight agent" service must be running; with Smart App Control on, Windows does not let it run (see [Add a computer](add-a-computer)).
- Press :refresh: to look again. A computer that just joined can take a few seconds.

## Portlight asks you to sign in again
Tailscale asks each device to sign in again after a while (its "key expiry"). Sign in again, as the first time: see [Your tailnet](getting-started#your-tailnet). In Tailscale's admin console you can turn key expiry off for a device.

## No picture, or a black screen
- The screen says what happened: "did not answer", "refused the connection", or why it closed. **Reconnect** tries again.
- A connection that was lost (the computer or its agent restarted, the network went away) is noticed within seconds, and the screen connects again by itself for about a minute.
- "Refused the connection": is the agent running on that computer?

## Another device took the screen
One device at a time sees a computer. When another device connects to it, this one says so; **Reconnect** takes it back.

## It is slow
- :relay: on a computer's card means its connection goes through a Tailscale relay: slower than :direct: a direct one. It may turn direct after a little while.
- Over mobile data, the list's pictures come less often.
- Several computers open at once: only the one in front sends its picture.
- Files between two Windows computers move at about 20 MB/s, even on a fast home network: on Windows, Tailscale's own networking sends one small piece at a time. Over the internet your connection is usually the slower part.

## No sound, or no microphone
See [Sound and microphone](sound): which computers have sound, and which have a microphone.

## Files do not go
Files go only to computers with the agent, and an up-to-date one. See [Files](files).

## Claude cannot reach a computer
- Settings → Claude: is the computer's switch **Off**?
- The computer must be on, with its agent running. Claude says what Portlight told it.

## The log
On Linux and Windows, Portlight writes what it does, with the time, into a log file:
- Linux: `~/.local/share/portlight/logs/portlight.log`
- Windows: `%LOCALAPPDATA%\Portlight\logs\portlight.log`

When something goes wrong, the log says what happened. Past 5 MB it starts again, and the one before is kept as `portlight.log.1`. What you type is not in it.
