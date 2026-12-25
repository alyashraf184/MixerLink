# User guide

MixerLink connects FL Studio on several computers in the same local network. One person moves a fader, the others see it move.
First do the [setup](SETUP_WINDOWS.md).

> This guide describes version 0.1.0 as it is designed. It is still being built and tested.

## Before a session

1. **Save your project under a new name.** Live edits change your open project. A copy is the best protection.
2. Everybody opens the **same project**. MixerLink sends "mixer track 7, volume 80%", not the sound itself. If track 7 is something
   else for the other person, the edit makes no sense there.
3. Start loopMIDI, FL Studio and MixerLink. Press **Let's make music** on the welcome page.
4. Look at **Is this PC ready?** on the Home page. If a step needs attention, **Finish the setup** leads you to it.

No second computer? Try the [demo mode](../README.md#try-the-demo) first. Everything in it is made up.

## Start or join a room

**Host (opens the room)**

1. Create a room and give it a name.
2. Send the **invite** or the **room code** to your friends, in a private chat. Treat it like a password.
3. When somebody wants to join, check the name, choose a role and press **Approve**.
   "Remember this device" lets that computer in next time without asking. It still needs the new room code.

**Guest**

1. Paste the invite. Or choose the room from the list, or type the host's address, and enter the code.
2. Wait until the host approves you.
3. If the room's values differ from your project, MixerLink tells you how many controls would change. The room's values are not written before you
   answer: take them, or keep yours and follow only new changes. New edits made in the room are written as they arrive. If
   you do not know the host well, switch on **Preview only** first.

While you are in a room, Home shows the latest edits, who is there, and four tiles: the link to FL Studio, how well your setups match,
files that wait for you, and the number of edits. Click a tile to open the page about it.

If the host leaves, the room closes. If your connection drops, MixerLink tries to reconnect.

## Roles

| Role | Sends edits | Receives edits | Offers files |
|---|---|---|---|
| Host | yes | yes | yes |
| Co-op | yes | yes | yes |
| Follow | no | yes | no |
| Inspector | no | no | no |

An Inspector sees setups and activity, but nothing changes in their FL Studio. The host can change roles, kick (remove from the room)
and ban (remove and keep out).

## What works live, and what does not

### Tier 1: live

These follow within the session, if your FL Studio version supports them. The FL Studio page shows what yours can do.

| Group | Controls |
|---|---|
| Transport | play, record, song or pattern mode, tempo, metronome, jumps in the song |
| Mixer | volume, pan, mute, solo, record arm, stereo separation, name, colour, the three EQ bands |
| Channel Rack | volume, pan, pitch, mute, solo, name, colour, mixer routing |
| Step sequencer | steps on and off |
| Patterns | name, colour |
| Playlist tracks | mute, solo, name, colour |
| Plugin knobs | knobs of a plugin that sits in the same place for everybody |
| Selection | which pattern, channel or track is selected. Off at first, because it moves the other person's view. |

When two people move the same fader, the last move wins, for everybody.

**Live notes** lets you play together on your MIDI keyboards. It carries notes, not sound, and it is off at first.

- To hear others, switch on *Play live notes from others*. The notes sound on the channel that is selected in your FL Studio.
- To send your own, choose your keyboard under *MIDI keyboard to send notes from*. You need the role Co-op or Host.

Most keyboards can serve only one program at a time. If MixerLink says that another program uses it, open Options > MIDI
settings in FL Studio, click your keyboard under *Input* and switch *Enable* off. MixerLink then plays your notes in FL Studio
itself. If you hear every note twice, both programs got it: switch off *Also play it in my FL Studio*. Pitch bend is not sent. Expect a small delay for the others: it is good for sketching ideas, not for a tight duet.

**Let others start recording** is off at first. While it is off, nobody else can switch on Record or arm a track in your
FL Studio. That matters if a microphone is set up there.

### Tier 2: needs a project file

FL Studio gives scripts no way to change these things in a running project:

* notes in the piano roll
* clips in the playlist, and automation
* adding, removing or replacing plugins, and choosing presets
* new channels, and samples

Save the project and **offer** it as a checkpoint. The others accept it and open it in FL Studio themselves.

### Tier 3: cannot work

* Hearing each other's audio. MixerLink sends no sound.
* Using a plugin you do not have. Everybody needs their own copy and licence. The setup comparison shows what is missing.
* Making different FL Studio or plugin versions behave the same.
* Playing perfectly in time together over the network. There is always a small delay.
* Rooms over the internet. MixerLink is made for one local network.

## Compare setups

The setup page lists FL Studio versions and plugins of everybody in the room and marks what is missing or different. MixerLink reads
version numbers from files. It never starts a plugin, so some show "version unknown". If one plugin has two names, tell
MixerLink that they are the same with an alias rule.

## Share files

1. Offer a project (`.flp`) or audio files. Nothing is sent yet.
2. The others press Accept or Decline. A "please take this" from the host still needs your click.
3. Every file is checked on arrival. It lands in `Documents\MixerLink`, unless you chose another folder.
   Existing files are never overwritten, and projects are never opened automatically.

> **Privacy:** a project file contains the full paths of your samples, often with your Windows user name, such as
> `C:\Users\YourName\Music\kick.wav`. MixerLink does not remove them. Offer projects only to people who may see that.

> **Safety:** a project from somebody else is untrusted. FL Studio and your plugins read what is inside. Accept files only from people
> you trust.

Samples are not packed into the `.flp`. Offer them too, or use FL Studio's own export as a zipped loop package and send that another way.

## Safety controls

| Control | What it does |
|---|---|
| **Pause** | Stops live sync on your PC at once. Files and the room stay. |
| **Dry run** | Shows what others change, but writes nothing to your FL Studio. |
| **Locks** | Protects a group, a mixer track or a channel from others. Works on your PC only. |
| **Undo last remote change** | Puts back what the last batch from others changed, for everybody. If that was "Use the room's values", only your project goes back, and MixerLink asks you again. |
| **Activity** | Shows who changed what, with old and new value. |
| **Backups** | Copies of project files that MixerLink made. Restore them under a new name. |

If you open another project during a session, MixerLink pauses sync and tells you. The new project's values are not sent.

## Questions

**Does it work with the FL Studio trial?** MixerLink does not check your licence. FL Studio's own limits, such as reopening saved projects,
still apply.

**Who can see my data?** Only people in the room. There is no account and no MixerLink server. Everything passes through the
host's computer, so the host can see all of it.

**Is it encrypted?** Yes, always. See the [threat model](THREAT_MODEL.md) for what that does and does not protect.

**Can the host break my project?** A dishonest host could send wrong edits. Join only people you trust, work on a copy, and use Follow or
Inspector when you only want to watch.

**A fader does not move for the others.** Check, on both sides: link Connected, not paused, not in dry run, control not locked, group switched
on in the settings, and a role that may send edits. "Rejected" in the activity list means the other project has something else in that place.

**Why does a knob jump back?** Somebody else moved it a moment later. The last move wins.

**Can I turn off the animations?** Yes, in Windows: Settings > Accessibility > Visual effects > Animation effects. MixerLink follows that
setting the next time it starts.

**How do I report a problem?** Export the support log in the app, read it, and attach it to a GitHub issue. For a security problem follow
[SECURITY.md](../SECURITY.md) instead.
