Claude can see and use your computers through Portlight: look at their screens, click and type, run commands, move files. Each computer has its switches, and you decide.

Claude works with Portlight on Linux and Windows, where Claude Code and the Claude app run.

## Connecting Claude
:settings: Settings → :claude: Claude:
- **Claude Code** → **Connect**.
- **Claude app** → **Connect**, for its chats. The Claude app reads it when it starts: close it and open it again.

Then ask Claude, in your own words, to look at a computer of your tailnet, or to do something on it.

Everything else in Portlight works the same without Claude.

## The switches
Under Claude in Settings, each computer of your tailnet has five switches, each **Off**, **Ask** or **On**:
- **Screen**: see its screens.
- **Control**: use its mouse and keyboard.
- **Commands**: run commands as its user.
- **Admin**: work as administrator (root).
- **Files**: read and write its files.

A new computer starts with every switch on **Ask**. **Off** refuses, and tells Claude which switch is off.

## Ask
With **Ask**, a window says what Claude wants, on which computer, exactly what (the command, the files, where it clicks), and why, in Claude's own words when it says:
- **Deny**: no.
- **Allow once**: this time.
- **Allow for 1 hour**: this kind of request on this computer, for an hour.

## Watching Claude work
When Claude looks at a screen or uses the mouse, that computer's screen opens here in a tab. You see Claude's own pointer, marked **Claude**, move and click.
- A bar at the bottom says :claude: **Claude is working**, and what it does.
- **Stop** stops Claude on that computer, until **Resume**.
- Claude goes on working on a computer whose tab is behind another.

## Recording Claude's work
The **Record** column in Settings → Claude records Claude's work on that computer by itself: from its first step on the screen to a minute after its last. See [Recording](recording).
