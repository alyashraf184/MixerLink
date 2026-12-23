"""Everything MixerLink asks FL Studio to do goes through this file.

FL Studio gained functions over the years, so nothing is assumed to exist: each
control is only offered when its functions are really there. `read` returns None
and `write` returns a reason code instead of raising.
"""

import ml_codec as codec

ML_FILE_VERSION = "0.1.0"

# Feature bits (mirror of proto/src/bridge.rs `feature`).
F_TRANSPORT = 1 << 0
F_TEMPO_WRITE = 1 << 1
F_METRONOME = 1 << 2
F_SONG_POSITION = 1 << 3
F_MIXER = 1 << 4
F_MIXER_ARM = 1 << 5
F_STEREO_SEPARATION = 1 << 6
F_MIXER_EQ = 1 << 7
F_CHANNELS = 1 << 8
F_CHANNEL_ROUTING = 1 << 9
F_STEPS = 1 << 10
F_PATTERNS = 1 << 11
F_PLAYLIST = 1 << 12
F_PLUGIN_PARAMS = 1 << 13
F_JAM = 1 << 14
F_SAFE_TO_EDIT = 1 << 15
F_SELECTION = 1 << 16

# From this API version on, channel functions accept "count all channels, not only
# the visible group" as their last argument.
GLOBAL_INDEX_API = 33
NO_PICKUP = 0           # midi.PIM_None
SONG_TICKS = 2          # midi.SONGLENGTH_ABSTICKS
FPT_METRONOME = 110     # midi.FPT_Metronome
FULL_VST_PARAMS = 4240  # VSTs report this many; the last 144 are MIDI controllers
FIRST_MIDI_CC_PARAM = 4096


def _load(name):
    try:
        return __import__(name)
    except ImportError:
        return None


def _has(module, *names):
    return module is not None and all(hasattr(module, n) for n in names)


def _at_once(put, *args):
    """Calls a function of FL Studio that takes a pickup mode as its last argument.

    "Pickup" means that a control ignores new values until they pass its current one. It is
    made for real knobs. Without the argument, FL Studio 24.1.2 does this for plugins in the
    mixer: the call seems to work, but nothing happens.
    """
    try:
        put(*args, NO_PICKUP)
    except TypeError:
        put(*args)  # an old version without this argument


def _color(value):
    return int(value) & 0xFFFFFF


def _name(value):
    return codec.clean_text(value, codec.MAX_LABEL)


class FlStudio:
    """The parts of FL Studio's scripting API that MixerLink uses."""

    def __init__(self):
        self.transport = _load("transport")
        self.mixer = _load("mixer")
        self.channels = _load("channels")
        self.patterns = _load("patterns")
        self.playlist = _load("playlist")
        self.plugins = _load("plugins")
        self.general = _load("general")
        self.ui = _load("ui")
        self.device = _load("device")
        self.midi = _load("midi")

        self.api_version = self._quiet(0, lambda: int(self.general.getVersion()))
        self.global_index = self.api_version >= GLOBAL_INDEX_API
        self.plain_pitch = False
        # (tag, parameter) -> function(a, c) reading, function(a, c, value) writing
        self._readers = {}
        self._writers = {}
        self._add_transport()
        self._add_mixer()
        self._add_channels()
        self._add_patterns()
        self._add_playlist()
        self.features = self._find_features()

    @staticmethod
    def _quiet(default, call):
        """Runs `call`; any problem inside FL Studio gives `default`."""
        try:
            result = call()
        except Exception:
            return default
        return default if result is None else result

    # ------------------------------------------------------------ what exists

    def _add(self, tag, param, read, write=None):
        self._readers[(tag, param)] = read
        if write is not None:
            self._writers[(tag, param)] = write

    def _add_transport(self):
        t, tag = self.transport, codec.TRANSPORT
        if _has(t, "isPlaying", "start", "stop"):
            self._add(tag, 0, lambda a, c: bool(t.isPlaying()), self._write_playing)
        if _has(t, "isRecording", "record"):
            self._add(tag, 1, lambda a, c: bool(t.isRecording()),
                      lambda a, c, v: self._toggle(t.isRecording, t.record, v))
        if _has(t, "getLoopMode", "setLoopMode"):
            self._add(tag, 2, lambda a, c: int(t.getLoopMode()) == 1,
                      lambda a, c, v: self._toggle(t.getLoopMode, t.setLoopMode, v))
        if _has(self.mixer, "getCurrentTempo"):
            can_write = _has(self.mixer, "setCurrentTempo") or _has(self.general, "processRECEvent")
            self._add(tag, 3, lambda a, c: self._tempo_scale()[0],
                      self._write_tempo if can_write else None)
        if _has(self.ui, "isMetronomeEnabled"):
            write = None
            if _has(t, "globalTransport"):
                def press_metronome():
                    t.globalTransport(FPT_METRONOME, 1)

                def write(a, c, v):
                    self._toggle(self.ui.isMetronomeEnabled, press_metronome, v)
            self._add(tag, 4, lambda a, c: bool(self.ui.isMetronomeEnabled()), write)
        if _has(t, "getSongPos", "setSongPos"):
            self._add(tag, 5, lambda a, c: max(0, int(t.getSongPos(SONG_TICKS))),
                      lambda a, c, v: t.setSongPos(v, SONG_TICKS))

    def _add_mixer(self):
        m, tag = self.mixer, codec.MIXER
        if not _has(m, "trackCount"):
            return
        if _has(m, "getTrackVolume", "setTrackVolume"):
            self._add(tag, 0, lambda a, c: float(m.getTrackVolume(a)),
                      lambda a, c, v: _at_once(m.setTrackVolume, a, v))
        if _has(m, "getTrackPan", "setTrackPan"):
            self._add(tag, 1, lambda a, c: float(m.getTrackPan(a)),
                      lambda a, c, v: _at_once(m.setTrackPan, a, v))
        if _has(m, "isTrackMuted", "muteTrack"):
            self._add(tag, 2, lambda a, c: bool(m.isTrackMuted(a)),
                      lambda a, c, v: self._switch(m.isTrackMuted, m.muteTrack, a, v))
        if _has(m, "isTrackSolo", "soloTrack"):
            self._add(tag, 3, lambda a, c: bool(m.isTrackSolo(a)),
                      lambda a, c, v: self._switch(m.isTrackSolo, m.soloTrack, a, v))
        if _has(m, "isTrackArmed", "armTrack"):
            self._add(tag, 4, lambda a, c: bool(m.isTrackArmed(a)),
                      lambda a, c, v: self._toggle(lambda: m.isTrackArmed(a),
                                                   lambda: m.armTrack(a), v))
        if _has(m, "getTrackStereoSep", "setTrackStereoSep"):
            self._add(tag, 5, lambda a, c: float(m.getTrackStereoSep(a)),
                      lambda a, c, v: _at_once(m.setTrackStereoSep, a, v))
        if _has(m, "getTrackName", "setTrackName"):
            self._add(tag, 6, lambda a, c: _name(m.getTrackName(a)),
                      lambda a, c, v: m.setTrackName(a, v))
        if _has(m, "getTrackColor", "setTrackColor"):
            self._add(tag, 7, lambda a, c: _color(m.getTrackColor(a)),
                      lambda a, c, v: m.setTrackColor(a, v))
        for param, what in ((8, "EqGain"), (9, "EqFrequency"), (10, "EqBandwidth")):
            if _has(m, "get" + what, "set" + what):
                self._add_eq(param, getattr(m, "get" + what), getattr(m, "set" + what))

    def _add_eq(self, param, get, put):
        self._add(codec.MIXER, param, lambda a, c: float(get(a, c)),
                  lambda a, c, v: put(a, c, v))

    def _add_channels(self):
        ch, tag = self.channels, codec.CHANNEL
        if not _has(ch, "channelCount"):
            return
        # Extra arguments that newer versions need so that hidden groups count too.
        g = (True,) if self.global_index else ()
        mode_g = (0, True) if self.global_index else ()
        pitch_g = (0, 0, True) if self.global_index else ()
        if _has(ch, "getChannelVolume", "setChannelVolume"):
            self._add(tag, 0, lambda a, c: float(ch.getChannelVolume(a, *mode_g)),
                      lambda a, c, v: ch.setChannelVolume(a, v, *mode_g))
        if _has(ch, "getChannelPan", "setChannelPan"):
            self._add(tag, 1, lambda a, c: float(ch.getChannelPan(a, *g)),
                      lambda a, c, v: ch.setChannelPan(a, v, *mode_g))
        if _has(ch, "getChannelPitch", "setChannelPitch"):
            self._add(tag, 2, lambda a, c: self._read_pitch(a),
                      lambda a, c, v: ch.setChannelPitch(a, v, *pitch_g))
        if _has(ch, "isChannelMuted", "muteChannel"):
            self._add(tag, 3, lambda a, c: bool(ch.isChannelMuted(a, *g)),
                      lambda a, c, v: self._switch(ch.isChannelMuted, ch.muteChannel, a, v, g))
        if _has(ch, "isChannelSolo", "soloChannel"):
            self._add(tag, 4, lambda a, c: bool(ch.isChannelSolo(a, *g)),
                      lambda a, c, v: self._switch(ch.isChannelSolo, ch.soloChannel, a, v, g))
        if _has(ch, "getChannelName", "setChannelName"):
            self._add(tag, 5, lambda a, c: _name(ch.getChannelName(a, *g)),
                      lambda a, c, v: ch.setChannelName(a, v, *g))
        if _has(ch, "getChannelColor", "setChannelColor"):
            self._add(tag, 6, lambda a, c: _color(ch.getChannelColor(a, *g)),
                      lambda a, c, v: ch.setChannelColor(a, v, *g))
        if _has(ch, "getTargetFxTrack", "setTargetFxTrack"):
            self._add(tag, 7, lambda a, c: int(ch.getTargetFxTrack(a, *g)),
                      lambda a, c, v: ch.setTargetFxTrack(a, v, *g))

    def _read_pitch(self, index):
        ch = self.channels
        if self.global_index and not self.plain_pitch:
            try:
                return float(ch.getChannelPitch(index, 0, True))
            except SystemError:
                # FL Studio 24.1.2 has a bug: this function fails with more than one argument.
                self.plain_pitch = True
        if int(ch.channelCount(0)) != int(ch.channelCount(1)):
            # With one argument it counts visible channels only, so it could be another one.
            raise LookupError("a group filter hides channels")
        return float(ch.getChannelPitch(index))

    def _add_patterns(self):
        p, tag = self.patterns, codec.PATTERN
        if _has(p, "getPatternName", "setPatternName"):
            self._add(tag, 0, lambda a, c: _name(p.getPatternName(a)),
                      lambda a, c, v: p.setPatternName(a, v))
        if _has(p, "getPatternColor", "setPatternColor"):
            self._add(tag, 1, lambda a, c: _color(p.getPatternColor(a)),
                      lambda a, c, v: p.setPatternColor(a, v))

    def _add_playlist(self):
        p, tag = self.playlist, codec.PLAYLIST
        if not _has(p, "trackCount"):
            return
        if _has(p, "isTrackMuted", "muteTrack"):
            self._add(tag, 0, lambda a, c: bool(p.isTrackMuted(a)),
                      lambda a, c, v: self._switch(p.isTrackMuted, p.muteTrack, a, v))
        if _has(p, "isTrackSolo", "soloTrack"):
            self._add(tag, 1, lambda a, c: bool(p.isTrackSolo(a)),
                      lambda a, c, v: self._switch(p.isTrackSolo, p.soloTrack, a, v))
        if _has(p, "getTrackName", "setTrackName"):
            self._add(tag, 2, lambda a, c: _name(p.getTrackName(a)),
                      lambda a, c, v: p.setTrackName(a, v))
        if _has(p, "getTrackColor", "setTrackColor"):
            self._add(tag, 3, lambda a, c: _color(p.getTrackColor(a)),
                      lambda a, c, v: p.setTrackColor(a, v))

    def _find_features(self):
        readers, writers = self._readers, self._writers
        found = 0
        for bit, present in (
            (F_TRANSPORT, (codec.TRANSPORT, 0) in readers),
            (F_TEMPO_WRITE, (codec.TRANSPORT, 3) in writers),
            (F_METRONOME, (codec.TRANSPORT, 4) in writers),
            (F_SONG_POSITION, (codec.TRANSPORT, 5) in readers),
            (F_MIXER, (codec.MIXER, 0) in readers),
            (F_MIXER_ARM, (codec.MIXER, 4) in readers),
            (F_STEREO_SEPARATION, (codec.MIXER, 5) in readers),
            (F_MIXER_EQ, (codec.MIXER, 8) in readers),
            (F_CHANNELS, (codec.CHANNEL, 0) in readers),
            (F_CHANNEL_ROUTING, (codec.CHANNEL, 7) in readers),
            (F_STEPS, _has(self.channels, "channelCount", "getGridBit", "setGridBit")
             and _has(self.patterns, "patternNumber")),
            (F_PATTERNS, (codec.PATTERN, 0) in readers),
            (F_PLAYLIST, (codec.PLAYLIST, 0) in readers),
            (F_PLUGIN_PARAMS, _has(self.plugins, "isValid", "getPluginName", "getParamCount",
                                   "getParamName", "getParamValue", "setParamValue")),
            (F_JAM, _has(self.channels, "midiNoteOn", "selectedChannel")),
            (F_SAFE_TO_EDIT, _has(self.general, "safeToEdit")),
            (F_SELECTION, _has(self.patterns, "patternNumber", "jumpToPattern")
             and _has(self.channels, "selectedChannel", "selectOneChannel")
             and _has(self.mixer, "trackNumber", "setTrackNumber")),
        ):
            if present:
                found |= bit
        return found

    def has(self, feature):
        return bool(self.features & feature)

    def params_of(self, tag):
        """Parameter numbers that can be read for mixer tracks, channels and so on."""
        return sorted(p for t, p in self._readers if t == tag)

    # ------------------------------------------------------------ helpers for writing

    @staticmethod
    def _toggle(get, press, wanted):
        """For functions that only flip a switch: look first, press only if needed."""
        if bool(get()) != wanted:
            press()

    @staticmethod
    def _switch(get, put, index, wanted, extra=()):
        """Like _toggle, but newer versions can be told the wanted state directly."""
        if bool(get(index, *extra)) == wanted:
            return
        try:
            put(index, int(wanted), *extra)
        except TypeError:
            put(index)

    def _write_playing(self, a, c, wanted):
        # start() pauses when FL Studio is already playing, so look first.
        if bool(self.transport.isPlaying()) != wanted:
            if wanted:
                self.transport.start()
            else:
                self.transport.stop()

    def _tempo_scale(self):
        """(beats per minute, factor). Some versions report the tempo times 1000."""
        raw = float(self.mixer.getCurrentTempo(0))
        return (raw / 1000.0, 1000) if raw > 1000 else (raw, 1)

    def _write_tempo(self, a, c, bpm):
        if _has(self.mixer, "setCurrentTempo"):
            factor = self._tempo_scale()[1]
            self._quiet(None, lambda: self.mixer.setCurrentTempo(bpm * factor, 0))
            if abs(self._tempo_scale()[0] - bpm) < 0.01:
                return
        if _has(self.general, "processRECEvent") and _has(self.midi, "REC_Tempo"):
            flags = self.midi.REC_Control | self.midi.REC_UpdateControl
            self.general.processRECEvent(self.midi.REC_Tempo, int(round(bpm * 1000)), flags)

    # ------------------------------------------------------------ simple facts

    def fl_version(self):
        return str(self._quiet("", lambda: self.ui.getVersion()))

    def safe_to_edit(self):
        if not self.has(F_SAFE_TO_EDIT):
            return True
        return bool(self._quiet(False, self.general.safeToEdit))

    def output_connected(self):
        if not _has(self.device, "isAssigned"):
            return True
        return bool(self._quiet(True, self.device.isAssigned))

    def send(self, frame):
        self.device.midiOutSysex(frame)

    def hint(self, text):
        if _has(self.ui, "setHintMsg"):
            self._quiet(None, lambda: self.ui.setHintMsg(text))

    def mixer_track_count(self):
        """Tracks MixerLink watches: without the last one, which is FL's "Current" track."""
        count = self._quiet(0, lambda: int(self.mixer.trackCount()))
        return max(0, min(count - 1, codec.MAX_MIXER_TRACK + 1))

    def channel_count(self):
        def count():
            total = int(self.channels.channelCount(1))
            # Old versions number only the visible channels. While a group filter hides
            # some, the numbers would mean different channels, so channels are paused.
            if not self.global_index and int(self.channels.channelCount(0)) != total:
                return 0
            return total
        if not _has(self.channels, "channelCount"):
            return 0
        return min(self._quiet(0, count), codec.MAX_CHANNEL + 1)

    def playlist_track_count(self):
        if not _has(self.playlist, "trackCount"):
            return 0
        count = self._quiet(0, lambda: int(self.playlist.trackCount()))
        return min(count, codec.MAX_PLAYLIST_TRACK)

    def used_patterns(self):
        """Numbers of patterns that hold something or were renamed."""
        p = self.patterns
        if _has(p, "isPatternDefault", "patternMax"):
            last = min(self._quiet(0, lambda: int(p.patternMax())), codec.MAX_PATTERN)
            return [i for i in range(1, last + 1)
                    if not self._quiet(True, lambda: p.isPatternDefault(i))]
        if _has(p, "patternCount"):
            last = min(self._quiet(0, lambda: int(p.patternCount())), codec.MAX_PATTERN)
            return list(range(1, last + 1))
        return []

    def current_pattern(self):
        if not _has(self.patterns, "patternNumber"):
            return 0
        return self._quiet(0, lambda: int(self.patterns.patternNumber()))

    def pattern_steps(self, pattern):
        """How many steps to watch: at least 64, more for longer patterns, at most 256."""
        if not _has(self.patterns, "getPatternLength"):
            return 64
        beats = self._quiet(0, lambda: int(self.patterns.getPatternLength(pattern)))
        return max(64, min(256, beats * 4))

    def selected_channel(self):
        """Global number of the selected channel, or -1."""
        if not _has(self.channels, "selectedChannel"):
            return -1
        if self.global_index:
            return self._quiet(-1, lambda: int(self.channels.selectedChannel(1, 0, 1)))
        return self._quiet(-1, lambda: int(self.channels.selectedChannel()))

    def selected_mixer_track(self):
        if not _has(self.mixer, "trackNumber"):
            return -1
        return self._quiet(-1, lambda: int(self.mixer.trackNumber()))

    def ticks_per_beat(self):
        ticks = self._quiet(96, lambda: int(self.general.getRecPPQ()))
        return ticks if ticks > 0 else 96

    def song_length(self):
        return self._quiet(0, lambda: int(self.transport.getSongLength(SONG_TICKS)))

    # ------------------------------------------------------------ plugins

    def _plugin_args(self, host):
        """host is ("c", channel) or ("m", track, slot) -> arguments for FL's plugin calls."""
        if host[0] == "c":
            return host[1], -1, ((True,) if self.global_index else ())
        return host[1], host[2], ()

    def plugin_name(self, host):
        """The plugin's own name (not the user's label), or "" when there is none."""
        if not self.has(F_PLUGIN_PARAMS):
            return ""
        index, slot, g = self._plugin_args(host)

        def ask():
            if not self.plugins.isValid(index, slot, *g):
                return ""
            return str(self.plugins.getPluginName(index, slot, *((0,) + g if g else ())))
        return self._quiet("", ask)

    def guard(self, host):
        """Fingerprint of what sits at this place. Editing is refused when it differs.

        A channel without a plugin has one too (its type and an empty name). The result is
        never 0, because 0 on the wire means "no fingerprint" and is always refused.
        """
        name = self.plugin_name(host).lower()
        if host[0] == "m":
            prefix = "fx"
        else:
            g = (True,) if self.global_index else ()
            prefix = self._quiet(0, lambda: int(self.channels.getChannelType(host[1], *g)))
        return codec.crc32("{}|{}".format(prefix, name).encode("utf-8", "replace")) or 1

    def is_clip_channel(self, channel):
        """Audio clips (4) and automation clips (5) have no step sequencer."""
        g = (True,) if self.global_index else ()
        return self._quiet(0, lambda: int(self.channels.getChannelType(channel, *g))) in (4, 5)

    def plugin_param_count(self, host):
        index, slot, g = self._plugin_args(host)
        count = self._quiet(0, lambda: int(self.plugins.getParamCount(index, slot, *g)))
        return min(count, codec.MAX_PLUGIN_PARAM + 1)

    def plugin_param_name(self, host, param):
        index, slot, g = self._plugin_args(host)
        return str(self._quiet("", lambda: self.plugins.getParamName(param, index, slot, *g)))

    def _read_plugin(self, host, param):
        index, slot, g = self._plugin_args(host)
        return float(self.plugins.getParamValue(param, index, slot, *g))

    def _write_plugin(self, host, param, value):
        index, slot, g = self._plugin_args(host)
        if g:
            self.plugins.setParamValue(value, param, index, slot, NO_PICKUP, *g)
        else:
            _at_once(self.plugins.setParamValue, value, param, index, slot)

    # ------------------------------------------------------------ any control

    def read(self, key):
        """Current value of a control, already in wire form, or None if unreadable."""
        try:
            kind, _, _ = codec.domain(key)
            return codec.sanitize(key, kind, self._read(key))
        except Exception:
            return None

    def _read(self, key):
        tag, a, b, c = key
        if tag == codec.STEP:
            g = (True,) if self.global_index else ()
            return bool(self.channels.getGridBit(b, c, *g))
        if tag == codec.CHANNEL_PLUGIN:
            return self._read_plugin(("c", a), b)
        if tag == codec.MIXER_PLUGIN:
            return self._read_plugin(("m", a, c), b)
        if tag == codec.SELECTED_PATTERN:
            return self.patterns.patternNumber()
        if tag == codec.SELECTED_CHANNEL:
            channel = self.selected_channel()
            return channel if channel >= 0 else None
        if tag == codec.SELECTED_TRACK:
            return self.mixer.trackNumber()
        return self._readers[(tag, a if tag == codec.TRANSPORT else b)](a, c)

    def host_of(self, key):
        """The channel or mixer slot whose guard protects this key, or None."""
        tag, a, b, c = key
        if tag in (codec.CHANNEL, codec.CHANNEL_PLUGIN):
            return ("c", a)
        if tag == codec.STEP:
            return ("c", b)
        if tag == codec.MIXER_PLUGIN:
            return ("m", a, c)
        return None

    def _exists(self, key, value):
        tag, a, b, c = key
        if tag in (codec.CHANNEL, codec.CHANNEL_PLUGIN, codec.STEP):
            if (b if tag == codec.STEP else a) >= self.channel_count():
                return False
            if tag == codec.CHANNEL and b == 7:
                return value < self.mixer_track_count()
        if tag in (codec.MIXER, codec.MIXER_PLUGIN):
            return a < self.mixer_track_count() and (
                tag == codec.MIXER or b < self.plugin_param_count(("m", a, c)))
        if tag == codec.CHANNEL_PLUGIN:
            return b < self.plugin_param_count(("c", a))
        if tag == codec.PLAYLIST:
            return a <= self.playlist_track_count()
        if tag == codec.SELECTED_CHANNEL:
            return value < self.channel_count()
        if tag == codec.SELECTED_TRACK:
            return value < self.mixer_track_count()
        return True

    def _supported(self, key):
        tag, a, b, _ = key
        if tag == codec.STEP:
            return self.has(F_STEPS)
        if tag in (codec.CHANNEL_PLUGIN, codec.MIXER_PLUGIN):
            return self.has(F_PLUGIN_PARAMS)
        if tag in (codec.SELECTED_PATTERN, codec.SELECTED_CHANNEL, codec.SELECTED_TRACK):
            return self.has(F_SELECTION)
        return (tag, a if tag == codec.TRANSPORT else b) in self._writers

    def check(self, key, guard, value):
        """Why this change must not be made, or None when it is fine."""
        if not self._supported(key):
            return codec.UNSUPPORTED
        try:
            if not self._exists(key, value):
                return codec.OUT_OF_RANGE
            host = self.host_of(key)
            if host is not None and self.guard(host) != guard:
                return codec.GUARD_MISMATCH
        except Exception:
            return codec.FAILED
        return None

    def write(self, key, value):
        """Makes a change that `check` allowed. Returns None or a reason code."""
        tag, a, b, c = key
        g = (True,) if self.global_index else ()
        try:
            if tag == codec.STEP:
                self.channels.setGridBit(b, c, int(value), *g)
            elif tag == codec.CHANNEL_PLUGIN:
                self._write_plugin(("c", a), b, value)
            elif tag == codec.MIXER_PLUGIN:
                self._write_plugin(("m", a, c), b, value)
            elif tag == codec.SELECTED_PATTERN:
                self.patterns.jumpToPattern(value)
            elif tag == codec.SELECTED_CHANNEL:
                self.channels.selectOneChannel(value, *g)
            elif tag == codec.SELECTED_TRACK:
                self.mixer.setTrackNumber(value)
            else:
                self._writers[(tag, a if tag == codec.TRANSPORT else b)](a, c, value)
        except Exception:
            return codec.FAILED
        return None

    # ------------------------------------------------------------ live notes

    def note(self, channel, note, velocity):
        """velocity 0 releases the note."""
        self._quiet(None, lambda: self.channels.midiNoteOn(channel, note, velocity))

    def control_change(self, channel, controller, value):
        """Moves a MIDI controller of a VST. Returns False if the plugin has none."""
        host = ("c", channel)
        param = FIRST_MIDI_CC_PARAM + controller
        if not self.has(F_PLUGIN_PARAMS) or self.plugin_param_count(host) < FULL_VST_PARAMS:
            return False
        try:
            self._write_plugin(host, param, value / 127.0)
        except Exception:
            return False
        return True
