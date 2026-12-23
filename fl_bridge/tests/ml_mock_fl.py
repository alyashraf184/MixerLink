"""A pretend FL Studio: modules with the same function names, backed by plain dicts.

Used by the unit tests and by the Rust end-to-end test (ml_stdio_host.py).
"""

import sys
import types

MODULE_NAMES = ("transport", "mixer", "channels", "patterns", "playlist", "plugins",
                "general", "ui", "device", "midi")


class Channel:
    def __init__(self, name, kind=0, plugin="", params=0):
        self.name = name
        self.kind = kind
        self.plugin = plugin
        self.params = [0.5] * params
        self.volume = 0.78125
        self.pan = 0.0
        self.pitch = 0.0
        self.muted = False
        self.solo = False
        self.color = 0x565148
        self.target = 0
        self.steps = {}         # pattern -> set of steps


class Track:
    def __init__(self, name, volume=0.8):
        self.name = name
        self.volume = volume
        self.pan = 0.0
        self.muted = False
        self.solo = False
        self.armed = False
        self.separation = 0.0
        self.color = 0x636F65
        self.eq = {"Gain": [0.5] * 3, "Frequency": [0.1, 0.5, 0.9], "Bandwidth": [0.5] * 3}
        self.slots = {}         # slot -> [plugin name, params]


class FakeStudio:
    """The project and everything FL Studio would do with it."""

    def __init__(self, api_version=38, without=()):
        self.api_version = api_version
        self.without = set(without)
        self.sent = []
        self.hints = []
        self.notes = []
        self.presses = []
        self.now = 1000.0
        self.safe = True
        self.quantum = 0.0      # > 0: volumes are rounded to multiples of this
        self.call_cost = 0.0    # fake seconds every FL call takes
        self.calls = 0
        self.hidden_channels = 0
        self.knob_steps = 0  # some plugin knobs have fixed steps, 0 = smooth
        self.pitch_bug = False  # True behaves like the real FL Studio 24.1.2
        self.new_project()

    def new_project(self):
        self.playing = False
        self.recording = False
        self.song_mode = False
        self.tempo = 130.0
        self.metronome = False
        self.position = 0
        self.tracks = [Track("Master")] + [Track("Insert %d" % i) for i in range(1, 126)]
        self.tracks.append(Track("Current"))
        self.channels = [Channel("Kick"), Channel("Clap"),
                         Channel("3x Osc", 2, "3x Osc", 40),
                         Channel("Serum", 2, "Serum", 4240)]
        self.pattern = 1
        self.patterns = {}      # number -> [name, colour]
        self.playlist = [Track("Track %d" % i) for i in range(1, 501)]
        self.selected_channel = 0
        self.selected_track = 1

    def clock(self):
        return self.now

    def rounded(self, value):
        return round(value / self.quantum) * self.quantum if self.quantum else value

    def install(self):
        """Puts the pretend modules where `import mixer` finds them."""
        built = self._build()
        for name in MODULE_NAMES:
            module = types.ModuleType(name)
            for function_name, value in built[name].items():
                full = name + "." + function_name
                if full not in self.without:
                    setattr(module, function_name, self._counted(value))
            sys.modules[name] = module

    def _counted(self, value):
        if not callable(value):
            return value

        def call(*args):
            self.calls += 1
            self.now += self.call_cost
            return value(*args)
        return call

    # Pressing solo mutes everybody else, like the real program.
    @staticmethod
    def _solo(items, index, value):
        item = items[index]
        wanted = (not item.solo) if value == -1 else bool(value)
        for other in items:
            other.solo = False
            other.muted = wanted
        item.solo = wanted
        item.muted = False

    @staticmethod
    def _mute(item, value):
        item.muted = (not item.muted) if value == -1 else bool(value)

    def _build(self):
        new_api = self.api_version >= 33

        def channel(index, use_global=False):
            if use_global or not self.hidden_channels:
                return self.channels[index]
            return self.channels[index + self.hidden_channels]

        def getter(name):
            if new_api:
                return lambda i, g=False: getattr(channel(i, g), name)
            return lambda i: getattr(channel(i), name)

        def put(name):
            if new_api:
                return lambda i, v, g=False: setattr(channel(i, g), name, v)
            return lambda i, v: setattr(channel(i), name, v)

        def host(index, slot, g=False):
            if slot < 0:
                item = channel(index, g)
                return [item.plugin, item.params] if item.plugin else None
            return self.tracks[index].slots.get(slot)

        def press(name):
            def do():
                self.presses.append(name)
                setattr(self, name, not getattr(self, name))
            return do

        def stop():
            self.playing = False
            self.position = 0

        def grid(c, pos, g=False):
            return int(pos in channel(c, g).steps.get(self.pattern, ()))

        def set_grid(c, pos, value, g=False):
            steps = channel(c, g).steps.setdefault(self.pattern, set())
            (steps.add if value else steps.discard)(pos)

        def param_name(p, i, slot=-1, g=False):
            params = host(i, slot, g)[1]
            if len(params) == 4240 and p >= 4096:
                return "MIDI CC #%d" % (p - 4096)
            return "Knob %d" % p if p < 200 else ""

        def set_param(value, p, i, slot=-1, pickup=None, g=False):
            if pickup != 0:
                return  # The real FL Studio 24.1.2 then ignores most calls, without an error.
            knobs = self.knob_steps
            host(i, slot, g)[1][p] = round(value * knobs) / knobs if knobs else value

        def old_set_param(value, p, i, slot=-1):
            set_param(value, p, i, slot, 0)

        def tempo_event(event, value, flags):
            assert event == 777
            self.tempo = value / 1000.0

        def metronome(command, value, *rest):
            assert command == 110
            self.presses.append("metronome")
            self.metronome = not self.metronome

        def set_track(field):
            if new_api and field in ("volume", "pan", "separation"):
                # The last argument is the pickup mode. Only 0 writes in every case.
                return lambda i, v, pickup: setattr(
                    self.tracks[i], field, self.rounded(v) if field == "volume" else v)
            return lambda i, v: setattr(self.tracks[i], field, v)

        def track_get(field):
            return lambda i, mode=0: getattr(self.tracks[i], field)

        def set_channel_volume(i, v, pickup=0, g=False):
            channel(i, g).volume = self.rounded(v)

        def arm(i):
            self.presses.append("arm")
            self.tracks[i].armed = not self.tracks[i].armed

        def send(frame):
            assert isinstance(frame, bytes)
            self.sent.append(frame)

        mixer = {
            "trackCount": lambda: len(self.tracks),
            "getTrackVolume": track_get("volume"), "setTrackVolume": set_track("volume"),
            "getTrackPan": track_get("pan"), "setTrackPan": set_track("pan"),
            "isTrackMuted": track_get("muted"),
            "muteTrack": lambda i, v=-1: self._mute(self.tracks[i], v),
            "isTrackSolo": track_get("solo"),
            "soloTrack": lambda i, v=-1, m=-1: self._solo(self.tracks, i, v),
            "isTrackArmed": track_get("armed"), "armTrack": arm,
            "getTrackStereoSep": track_get("separation"),
            "setTrackStereoSep": set_track("separation"),
            "getTrackName": track_get("name"), "setTrackName": set_track("name"),
            # The real function returns a signed number with a filled top byte.
            "getTrackColor": lambda i: self.tracks[i].color - 0x1000000,
            "setTrackColor": set_track("color"),
            "getCurrentTempo": lambda as_int=0: (int(self.tempo) if as_int
                                                 else self.tempo * 1000),
            "trackNumber": lambda: self.selected_track,
            "setTrackNumber": lambda i, flags=0: setattr(self, "selected_track", i),
        }
        if self.api_version >= 38:
            mixer["setCurrentTempo"] = lambda v, as_int=0: setattr(self, "tempo", v / 1000.0)
        if self.api_version >= 35:
            for what in ("Gain", "Frequency", "Bandwidth"):
                mixer["getEq" + what] = lambda i, b, w=what: self.tracks[i].eq[w][b]

                def set_eq(i, b, v, w=what):
                    self.tracks[i].eq[w][b] = v
                mixer["setEq" + what] = set_eq

        def get_pitch(i, *extra):
            if extra and self.pitch_bug:
                raise SystemError("More keyword list entries (3) than format specifiers (2)")
            return channel(i, extra[1] if len(extra) > 1 else False).pitch

        channels = {
            "channelCount": lambda mode=0: (len(self.channels) if mode
                                            else len(self.channels) - self.hidden_channels),
            "getChannelVolume": lambda i, db=0, g=False: channel(i, g).volume,
            "setChannelVolume": set_channel_volume,
            "getChannelPan": getter("pan"),
            "setChannelPan": lambda i, v, p=0, g=False: setattr(channel(i, g), "pan", v),
            "getChannelPitch": get_pitch,
            "setChannelPitch": lambda i, v, u=0, p=0, g=False: setattr(channel(i, g), "pitch", v),
            "isChannelMuted": getter("muted"),
            "isChannelSolo": getter("solo"),
            "getChannelName": getter("name"), "setChannelName": put("name"),
            "getChannelColor": getter("color"), "setChannelColor": put("color"),
            "getChannelType": getter("kind"),
            "getTargetFxTrack": getter("target"), "setTargetFxTrack": put("target"),
            "getGridBit": grid, "setGridBit": set_grid,
            "midiNoteOn": lambda i, n, v, c=-1: self.notes.append((i, n, v)),
        }
        if new_api:
            channels["muteChannel"] = lambda i, v=-1, g=False: self._mute(channel(i, g), v)
            channels["soloChannel"] = lambda i, v=-1, g=False: self._solo(self.channels, i, v)
            channels["selectedChannel"] = lambda none=0, off=0, g=0: self.selected_channel
            channels["selectOneChannel"] = (
                lambda i, g=False: setattr(self, "selected_channel", i))
        else:
            channels["muteChannel"] = lambda i: self._mute(channel(i), -1)
            channels["soloChannel"] = lambda i: self._solo(self.channels, i, -1)
            channels["selectedChannel"] = lambda: self.selected_channel
            channels["selectOneChannel"] = lambda i: setattr(self, "selected_channel", i)
        pattern = lambda i: self.patterns.setdefault(i, ["Pattern %d" % i, 0x202020])
        return {
            "transport": {
                "start": press("playing"), "stop": stop, "record": press("recording"),
                "isPlaying": lambda: int(self.playing),
                "isRecording": lambda: int(self.recording),
                "getLoopMode": lambda: int(self.song_mode), "setLoopMode": press("song_mode"),
                "getSongPos": lambda mode=0: self.position,
                "setSongPos": lambda pos, mode=0: setattr(self, "position", pos),
                "getSongLength": lambda mode=0: 96 * 64,
                "globalTransport": metronome,
            },
            "mixer": mixer,
            "channels": channels,
            "patterns": {
                "patternNumber": lambda: self.pattern,
                "patternCount": lambda: len(self.patterns), "patternMax": lambda: 999,
                "isPatternDefault": lambda i: i not in self.patterns,
                "getPatternName": lambda i: (self.patterns.get(i) or ["Pattern %d" % i])[0],
                "setPatternName": lambda i, v: pattern(i).__setitem__(0, v),
                "getPatternColor": lambda i: (self.patterns.get(i) or [0, 0x202020])[1],
                "setPatternColor": lambda i, v: pattern(i).__setitem__(1, v),
                "getPatternLength": lambda i: 4,
                "jumpToPattern": lambda i: setattr(self, "pattern", i),
            },
            "playlist": {
                "trackCount": lambda: len(self.playlist),
                "getTrackName": lambda i: self.playlist[i - 1].name,
                "setTrackName": lambda i, v: setattr(self.playlist[i - 1], "name", v),
                "getTrackColor": lambda i: self.playlist[i - 1].color,
                "setTrackColor": lambda i, v: setattr(self.playlist[i - 1], "color", v),
                "isTrackMuted": lambda i: self.playlist[i - 1].muted,
                "muteTrack": lambda i, v=-1: self._mute(self.playlist[i - 1], v),
                "isTrackSolo": lambda i: self.playlist[i - 1].solo,
                "soloTrack": lambda i, v=-1, g=False: self._solo(self.playlist, i - 1, v),
            },
            "plugins": {
                "isValid": lambda i, slot=-1, g=False: host(i, slot, g) is not None,
                "getPluginName": lambda i, slot=-1, user=0, g=False: host(i, slot, g)[0],
                "getParamCount": lambda i, slot=-1, g=False: len(host(i, slot, g)[1]),
                "getParamName": param_name,
                "getParamValue": lambda p, i, slot=-1, g=False: host(i, slot, g)[1][p],
                "setParamValue": set_param if new_api else old_set_param,
            },
            "general": {
                "getVersion": lambda: self.api_version,
                "safeToEdit": lambda: int(self.safe),
                "processRECEvent": tempo_event,
                "getRecPPQ": lambda: 96,
            },
            "ui": {
                "getVersion": lambda mode=4: "24.2.2",
                "setHintMsg": self.hints.append,
                "isMetronomeEnabled": lambda: self.metronome,
            },
            "device": {"midiOutSysex": send, "isAssigned": lambda: True},
            "midi": {"REC_Tempo": 777, "REC_Control": 1, "REC_UpdateControl": 16},
        }
