# What MixerLink can do inside FL Studio

MixerLink reaches FL Studio only through its official MIDI scripting functions. This table
lists every action, the function behind it, and how sure we are that it works.

**Status**

* `Verified-Against-Docs-Stub`: the call matches the documented function and passes the tests
  with a *pretend* FL Studio (`fl_bridge/tests`). Nobody has watched it work in the real program.
* `Requires-Live-FL-Test`: the same tests pass, but the real behaviour could differ in a way a
  pretend FL Studio cannot show. The note says what to look at.
* `Live-Verified`: seen working in the real FL Studio Producer Edition 24.1.2.4394 (scripting version
  37) on Windows 11, on 23 and 24 December 2026, in a new project made from FL Studio's own template.
  MixerLink wrote a value, FL Studio reported it back, and the old value was restored. Other versions,
  other plugins and big projects were not tried.

**Min API** is the scripting version from `general.getVersion()`. "any" means that we know of no
minimum. The script never trusts the number alone: it looks whether the function exists, and
MixerLink greys out what is missing.

## Tier 1: synchronised live

| Action | FL Studio function | Min API | Access | Status |
|---|---|---|---|---|
| Play / stop | `transport.isPlaying`, `start`, `stop` | any | read, write | Live-Verified |
| Record on/off | `transport.isRecording`, `record` (a switch: we look first) | any | read, write | Requires-Live-FL-Test: FL Studio may open a "what to record" window. Remote "on" is ignored by default, see below |
| Pattern / song mode | `transport.getLoopMode`, `setLoopMode` (a switch) | any | read, write | Live-Verified |
| Tempo | `mixer.getCurrentTempo`, `setCurrentTempo` | read any, write 38 | read, write | Requires-Live-FL-Test: reading is Live-Verified, but the tested FL Studio has API 37 and uses the row below for writing |
| Tempo, older versions | `general.processRECEvent(REC_Tempo, …)` | any | write | Live-Verified |
| Metronome | `ui.isMetronomeEnabled`, `transport.globalTransport(FPT_Metronome)` | any | read, write | Live-Verified |
| Song position jumps | `transport.getSongPos(2)`, `setSongPos(…, 2)` | any | read, write | Requires-Live-FL-Test: a jump while stopped was seen working. Not tried: during playback, where jumps are told by timing and the first pass of a loop may look like a jump |
| Mixer volume, pan | `mixer.get/setTrackVolume`, `get/setTrackPan` | any | read, write | Live-Verified |
| Mixer mute | `mixer.isTrackMuted`, `muteTrack` | any | read, write | Live-Verified |
| Mixer solo | `mixer.isTrackSolo`, `soloTrack` | any | read, write | Live-Verified: the mutes caused by a solo are not reported, and FL Studio undid them afterwards |
| Mixer record arm | `mixer.isTrackArmed`, `armTrack` (a switch) | any | read, write | Verified-Against-Docs-Stub. Remote "on" is ignored by default, see below |
| Stereo separation | `mixer.get/setTrackStereoSep` | any | read, write | Live-Verified |
| Mixer name, colour | `mixer.get/setTrackName`, `get/setTrackColor` | any | read, write | Live-Verified |
| Mixer EQ, 3 bands | `mixer.get/setEqGain`, `…EqFrequency`, `…EqBandwidth` | 35 | read, write | Live-Verified: gain of all bands, frequency and width of the middle one |
| Channel volume, pan | `channels.get/setChannelVolume`, `get/setChannelPan` | any; 33 for hidden groups | read, write | Live-Verified |
| Channel pitch | `channels.get/setChannelPitch` | any; 33 for hidden groups | read, write | Live-Verified: relative to each channel's own pitch range. Reading pauses while a group filter hides channels, see below |
| Channel mute, solo | `channels.isChannelMuted`, `muteChannel`, `isChannelSolo`, `soloChannel` | any; 33 for hidden groups | read, write | Live-Verified |
| Channel name, colour | `channels.get/setChannelName`, `get/setChannelColor` | any; 33 for hidden groups | read, write | Live-Verified |
| Channel → mixer track | `channels.get/setTargetFxTrack` | 28 | read, write | Live-Verified |
| Steps on/off | `channels.getGridBit`, `setGridBit` | any; 33 for hidden groups | read, write | Live-Verified |
| Pattern name, colour | `patterns.get/setPatternName`, `get/setPatternColor` | any | read, write | Live-Verified |
| Playlist track mute, solo | `playlist.isTrackMuted`, `muteTrack`, `isTrackSolo`, `soloTrack` | any | read, write | Live-Verified |
| Playlist track name, colour | `playlist.get/setTrackName`, `get/setTrackColor` | any | read, write | Live-Verified |

Things to know:

* **Record and record arm** could switch on a microphone. So MixerLink ignores it when somebody else
  turns Record or a track's record arm *on*, unless you allow that in the settings. Turning them
  *off* does not need that permission. MixerLink itself decides this, not the FL Studio script.
* **Wrong plugin check.** Every edit of a channel, a step or a plugin knob carries a fingerprint of
  the channel type and plugin it was meant for. The script refuses an edit whose fingerprint is
  different or missing.
* **Steps** can only be read and written in the pattern that is open. An edit for another pattern
  waits (up to 4096 of them) and is made when somebody opens that pattern. The script watches the
  first 64 steps, or up to 256 in longer patterns.
* **Old versions (before API 33)** number only the channels of the visible group. While a group
  filter hides channels, MixerLink pauses channel sync instead of editing the wrong channel.
* **Mixer** tracks 0 (master) to 125 are watched. Tracks above that are not synchronised.
* **Automation** moves faders and knobs too, and FL Studio does not say who moved them. During
  playback, automated controls may be sent as if a person had moved them.

* **Pitch in FL Studio 24.1.2** has a bug: `getChannelPitch` fails with more than one argument. The
  script then uses one argument. That counts only visible channels, so while a group filter hides
  some, pitch changes made in FL Studio are not sent.
* **Pickup.** FL Studio can make a control ignore new values until they pass its current one. The
  script always switches this off for its own edits. Without that, FL Studio 24.1.2 silently ignored
  most edits of mixer plugins.

## Tier 2: works with limits

| Action | FL Studio function | Min API | Access | Status |
|---|---|---|---|---|
| Plugin knobs on a channel | `plugins.getParamValue`, `setParamValue` | any; 33 for hidden groups | read, write | Live-Verified with FLEX. Rounding and delay differ per plugin |
| Plugin knobs in a mixer slot | same, with a slot number | any | read, write | Live-Verified with Fruity Limiter, also knobs with fixed steps |
| Check that the same plugin is there | `plugins.isValid`, `getPluginName`, `channels.getChannelType` | any | read | Live-Verified for reading the names. Refusing a wrong plugin was only seen in the simulation |
| Live notes | `channels.midiNoteOn` | any | write | Live-Verified with FLEX: the level meter moved. Every note ends by itself after 30 seconds |
| Send live notes from a MIDI keyboard | None. MixerLink opens the keyboard itself | - | read | Live-Verified with Windows MIDI over a virtual cable. No real keyboard was tried |
| Live MIDI controllers | `plugins.setParamValue`, numbers 4096 and up | any | write | Requires-Live-FL-Test: VSTs only |
| Selected pattern | `patterns.patternNumber`, `jumpToPattern` | any | read, write | Live-Verified |
| Selected channel | `channels.selectedChannel`, `selectOneChannel` | any; 33 for hidden groups | read, write | Live-Verified |
| Selected mixer track | `mixer.trackNumber`, `setTrackNumber` | any | read, write | Live-Verified |
| Text in the hint bar | `ui.setHintMsg` | any | write | Live-Verified |
| Wait while editing is unsafe | `general.safeToEdit` | 29 | read | Requires-Live-FL-Test |
| Notice that a project was opened | `OnProjectLoad` | any | read | Live-Verified with a new project from the menu |
| Talk to MixerLink | `device.midiOutSysex`, `OnSysEx` | any | read, write | Live-Verified. Needs both loopMIDI ports set up in FL Studio |

Plugin knobs are *watched* only for plugins somebody is probably working on: the selected
channel, the selected mixer track, and the last 8 channels FL Studio reported as changed. Of
each plugin the first 128 named knobs are watched. A knob can be *written* on any plugin.

## Tier 3: not possible live

FL Studio has no scripting function for these. MixerLink does not pretend otherwise: share the
project file instead (Files screen), and the other person opens it.

| Action | Why not | What to do |
|---|---|---|
| Add, remove or replace a plugin | No function to load a plugin | The compare screen shows who misses what |
| Copy a commercial plugin to somebody | Not technically or legally ours to do | Everybody installs their own licensed copy |
| Edit notes in the piano roll | Only a manual tool inside FL Studio's own piano roll window | Send the project file, or a MIDI or `.fsc` score file |
| Move, add or cut playlist clips | No function for clips | Send the project file |
| Edit automation curves | No function | Send the project file |
| Load samples, change sampler settings | No function | Send the sample or project file |
| Add or delete channels, tracks, patterns | No reliable function | Agree on one project first, then work live |
| Pitch bend for live notes | No function; ignored, with a message in the log | Send notes and controllers only |
| Sync audio or play in time together | Computers on a network are never at exactly the same moment | Play / stop is synchronised, sound is not |

## What the tests cover

| Test | What it proves |
|---|---|
| `fl_bridge/tests/test_fl_script_mock.py` | The script's logic, limits and message format, in FL Studio's own Python |
| `crates/mixerlink-fl-bridge/tests/python_end_to_end.rs` | MixerLink's real link code and the real script understand each other |
| `crates/mixerlink-fl-bridge/tests/link.rs` | The link survives missing ports, silence, lost and damaged data |

None of them proves that FL Studio itself behaves as documented. Only a live test does, and it is
needed again for every new FL Studio version. The live test of December 2026 found two mistakes that
all tests above had missed (pitch and mixer plugins). The pretend FL Studio now has the same quirks.

In the live test, edits also travelled through a real encrypted room on one PC: a guest with a
simulated FL Studio changed tempo, faders, mutes and steps in the real one, and mouse moves in the
real one reached the guest. Two PCs with two real FL Studios were not tried.
