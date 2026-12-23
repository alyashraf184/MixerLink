# What MixerLink can do inside FL Studio

MixerLink reaches FL Studio only through its official MIDI scripting functions. This table
lists every action, the function behind it, and how sure we are that it works.

**Status**

* `Verified-Against-Docs-Stub`: the call matches the documented function and passes the tests
  with a *pretend* FL Studio (`fl_bridge/tests`). Nobody has watched it work in the real program.
* `Requires-Live-FL-Test`: the same tests pass, but the real behaviour could differ in a way a
  pretend FL Studio cannot show. The note says what to look at.
* `Live-Verified`: seen working in the real FL Studio. No row has this yet.

**Min API** is the scripting version from `general.getVersion()`. "any" means that we know of no
minimum. The script never trusts the number alone: it looks whether the function exists, and
MixerLink greys out what is missing.

## Tier 1: synchronised live

| Action | FL Studio function | Min API | Access | Status |
|---|---|---|---|---|
| Play / stop | `transport.isPlaying`, `start`, `stop` | any | read, write | Verified-Against-Docs-Stub |
| Record on/off | `transport.isRecording`, `record` (a switch: we look first) | any | read, write | Requires-Live-FL-Test: FL Studio may open a "what to record" window. Remote "on" is ignored by default, see below |
| Pattern / song mode | `transport.getLoopMode`, `setLoopMode` (a switch) | any | read, write | Verified-Against-Docs-Stub |
| Tempo | `mixer.getCurrentTempo`, `setCurrentTempo` | read any, write 38 | read, write | Requires-Live-FL-Test: unit (BPM or BPM × 1000) is detected |
| Tempo, older versions | `general.processRECEvent(REC_Tempo, …)` | any | write | Requires-Live-FL-Test |
| Metronome | `ui.isMetronomeEnabled`, `transport.globalTransport(FPT_Metronome)` | any | read, write | Verified-Against-Docs-Stub |
| Song position jumps | `transport.getSongPos(2)`, `setSongPos(…, 2)` | any | read, write | Requires-Live-FL-Test: jumps are told from playback by timing; the first pass of a loop may look like a jump |
| Mixer volume, pan | `mixer.get/setTrackVolume`, `get/setTrackPan` | any | read, write | Verified-Against-Docs-Stub |
| Mixer mute | `mixer.isTrackMuted`, `muteTrack` | any | read, write | Verified-Against-Docs-Stub |
| Mixer solo | `mixer.isTrackSolo`, `soloTrack` | any | read, write | Requires-Live-FL-Test: the mutes caused by a solo are not reported; check what FL restores afterwards |
| Mixer record arm | `mixer.isTrackArmed`, `armTrack` (a switch) | any | read, write | Verified-Against-Docs-Stub. Remote "on" is ignored by default, see below |
| Stereo separation | `mixer.get/setTrackStereoSep` | any | read, write | Verified-Against-Docs-Stub |
| Mixer name, colour | `mixer.get/setTrackName`, `get/setTrackColor` | any | read, write | Verified-Against-Docs-Stub |
| Mixer EQ, 3 bands | `mixer.get/setEqGain`, `…EqFrequency`, `…EqBandwidth` | 35 | read, write | Requires-Live-FL-Test |
| Channel volume, pan | `channels.get/setChannelVolume`, `get/setChannelPan` | any; 33 for hidden groups | read, write | Verified-Against-Docs-Stub |
| Channel pitch | `channels.get/setChannelPitch` | any; 33 for hidden groups | read, write | Requires-Live-FL-Test: relative to each channel's own pitch range |
| Channel mute, solo | `channels.isChannelMuted`, `muteChannel`, `isChannelSolo`, `soloChannel` | any; 33 for hidden groups | read, write | Requires-Live-FL-Test: same solo question as the mixer |
| Channel name, colour | `channels.get/setChannelName`, `get/setChannelColor` | any; 33 for hidden groups | read, write | Verified-Against-Docs-Stub |
| Channel → mixer track | `channels.get/setTargetFxTrack` | 28 | read, write | Verified-Against-Docs-Stub |
| Steps on/off | `channels.getGridBit`, `setGridBit` | any; 33 for hidden groups | read, write | Requires-Live-FL-Test |
| Pattern name, colour | `patterns.get/setPatternName`, `get/setPatternColor` | any | read, write | Verified-Against-Docs-Stub |
| Playlist track mute, solo | `playlist.isTrackMuted`, `muteTrack`, `isTrackSolo`, `soloTrack` | any | read, write | Requires-Live-FL-Test |
| Playlist track name, colour | `playlist.get/setTrackName`, `get/setTrackColor` | any | read, write | Verified-Against-Docs-Stub |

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

## Tier 2: works with limits

| Action | FL Studio function | Min API | Access | Status |
|---|---|---|---|---|
| Plugin knobs on a channel | `plugins.getParamValue`, `setParamValue` | any; 33 for hidden groups | read, write | Requires-Live-FL-Test: rounding and delay differ per plugin |
| Plugin knobs in a mixer slot | same, with a slot number | any | read, write | Requires-Live-FL-Test |
| Check that the same plugin is there | `plugins.isValid`, `getPluginName`, `channels.getChannelType` | any | read | Verified-Against-Docs-Stub |
| Live notes | `channels.midiNoteOn` | any | write | Requires-Live-FL-Test. Every note ends by itself after 30 seconds |
| Live MIDI controllers | `plugins.setParamValue`, numbers 4096 and up | any | write | Requires-Live-FL-Test: VSTs only |
| Selected pattern | `patterns.patternNumber`, `jumpToPattern` | any | read, write | Verified-Against-Docs-Stub |
| Selected channel | `channels.selectedChannel`, `selectOneChannel` | any; 33 for hidden groups | read, write | Verified-Against-Docs-Stub |
| Selected mixer track | `mixer.trackNumber`, `setTrackNumber` | any | read, write | Verified-Against-Docs-Stub |
| Text in the hint bar | `ui.setHintMsg` | any | write | Verified-Against-Docs-Stub |
| Wait while editing is unsafe | `general.safeToEdit` | 29 | read | Requires-Live-FL-Test |
| Notice that a project was opened | `OnProjectLoad` | any | read | Requires-Live-FL-Test |
| Talk to MixerLink | `device.midiOutSysex`, `OnSysEx` | any | read, write | Requires-Live-FL-Test: needs both loopMIDI ports set up in FL Studio |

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

None of them proves that FL Studio itself behaves as documented. Only a live test does.
