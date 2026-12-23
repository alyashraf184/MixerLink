"""The brain of the FL Studio script: notices edits, applies remote ones.

FL Studio calls the script about 50 times a second on the same thread that draws its
windows. So every call does a little work, checks the clock, and stops.

Vocabulary:
  key     (group, number, parameter, extra), the address of one control
  shadow  the last value we saw for each key; a difference means somebody edited it
  item    a handful of keys that are read together, for example one mixer track

State and edits are different things. A value is reported as *state* the first time we see
it, between StateBegin and StateEnd, and as an *edit* (a bare Changed) when it changes later:
  * The answer to RequestState is one long section with everything that is watched, default
    values too: MixerLink can only compare controls it has heard of. Left out are the song
    position (a moment, not a setting) and plugin knobs (thousands; see below).
  * Whatever comes into view afterwards (the steps of a newly opened pattern, a new channel,
    the knobs of the plugin just selected, a group that was switched on) follows in short
    sections of its own. Their first message is an empty Changed, which means "this is an
    addition, not a new baseline".
Edits made while a section is being sent wait and follow right after it.
"""

import time
from collections import OrderedDict, deque

import ml_capabilities as caps
import ml_codec as codec

ML_FILE_VERSION = "0.1.0"
SCRIPT_VERSION = "0.1.0"

LINK_TIMEOUT = 5.0          # seconds without a Ping before we stop talking
EDIT_BUDGET = 0.003         # seconds per idle call for urgent work
SCAN_BUDGET = 0.001         # seconds per idle call for the background check
CYCLE_PAUSE = 0.25          # shortest time between two complete background checks
BYTES_PER_IDLE = 2048       # MIDI bytes sent per idle call
BYTES_PER_MESSAGE = 512     # MIDI bytes sent right after receiving a message
CHANGES_PER_MESSAGE = 32    # small messages, so urgent ones never wait long
MAX_FRESH = 128             # values collected before a state section is sent
MAX_QUEUED_SETS = 4096
MAX_QUEUED_STEPS = 4096
MAX_CHANGES_WAITING = 8192
MAX_MESSAGES_WAITING = 256
MAX_DIRTY = 2048
ECHO_WINDOW = 1.0           # seconds a control may take to reach the value we wrote
LOAD_TIMEOUT = 60.0
LONGEST_NOTE = 30.0         # seconds after which a live note ends by itself
WATCHED_PLUGIN_PARAMS = 128
PLUGIN_PIECE = 32           # plugin knobs handled per item
WATCHED_DIRTY_CHANNELS = 8

# Bits of the Configure message; same order as ParamGroup::ALL in proto/src/daw.rs.
G_TRANSPORT, G_MIXER, G_CHANNELS, G_STEPS, G_PATTERNS, G_PLAYLIST, G_PLUGINS, G_SELECTION = (
    1 << n for n in range(8))
DEFAULT_GROUPS = 0x7F

# FL Studio's reasons for calling OnRefresh (midi.HW_Dirty_*).
_REFRESH_MIXER = 4 | 8192 | 16384
_REFRESH_CHANNELS = 4096 | 8192 | 16384 | 32768 | 65536
_REFRESH_STEPS = 1024 | 65536
_REFRESH_PATTERNS = 1024 | 8192 | 16384
_REFRESH_PLAYLIST = 2048 | 8192 | 16384
_REFRESH_PLUGINS = 512 | 4096

_SONG_POSITION = (codec.TRANSPORT, 5, 0, 0)
_SELECTION_KEYS = ((codec.SELECTED_PATTERN, 0, 0, 0), (codec.SELECTED_CHANNEL, 0, 0, 0),
                   (codec.SELECTED_TRACK, 0, 0, 0))
# group tag -> (mute parameter, solo parameter)
_MUTE_SOLO = {codec.MIXER: (2, 3), codec.CHANNEL: (3, 4), codec.PLAYLIST: (0, 1)}
# group tag -> name parameter
_NAME_PARAM = {codec.MIXER: 6, codec.CHANNEL: 5, codec.PATTERN: 0, codec.PLAYLIST: 2}


def same_value(key, a, b):
    """Equal, ignoring rounding noise (mirror of ParamKey::same_value)."""
    kind, _, high = codec.domain(key)
    if kind == codec.FLOAT and a is not None and b is not None:
        return abs(a - b) <= (0.005 if high > 1.0 else 0.0005)
    return a == b


def close_enough(key, a, b):
    """Whether FL Studio's value `a` is a rounded form of `b`, which we wrote."""
    kind, low, high = codec.domain(key)
    if kind == codec.FLOAT and a is not None and b is not None:
        return abs(a - b) <= 0.02 * (1.0 if high > 1.0 else high - low)
    return a == b


class Outbox:
    """Bounded queue towards MixerLink. Newer values replace older ones that still wait."""

    def __init__(self):
        self._next_id = 0       # grows by one per message, so MixerLink notices gaps
        self.clear()

    def clear(self):
        self._holding = False       # a baseline is being sent, edits must wait
        self._in_section = False    # between StateBegin and StateEnd
        self._urgent = deque()
        self._ordered = deque()
        self._frames = deque()
        self._changes = OrderedDict()

    def urgent(self, msg_type, fields):
        """Small answers that may overtake value changes."""
        if len(self._urgent) < MAX_MESSAGES_WAITING:
            self._urgent.append((msg_type, fields))

    def ordered(self, msg_type, fields):
        """State messages; sent in order."""
        self._ordered.append((msg_type, fields))

    def begin_baseline(self):
        """Everything until the next StateEnd comes before any edit."""
        self._holding = True
        self._ordered.append((codec.STATE_BEGIN, {}))

    def section(self, changes):
        """A few values that came into view, as an addition to the baseline."""
        self._ordered.append((codec.STATE_BEGIN, {}))
        self._ordered.append((codec.CHANGED, {"changes": []}))
        for start in range(0, len(changes), CHANGES_PER_MESSAGE):
            piece = changes[start:start + CHANGES_PER_MESSAGE]
            self._ordered.append((codec.CHANGED, {"changes": piece}))
        self._ordered.append((codec.STATE_END, {}))

    def change(self, key, guard, kind, value):
        if key in self._changes or len(self._changes) < MAX_CHANGES_WAITING:
            self._changes[key] = (key, guard, kind, value)
            return True
        return False

    def discard(self, key):
        self._changes.pop(key, None)

    def waiting_keys(self):
        return list(self._changes)

    def forget_changes(self):
        self._changes.clear()
        self._ordered.clear()
        self._holding = False
        self._in_section = False

    def is_busy(self):
        """True when reading more state should wait for MIDI to catch up."""
        return len(self._ordered) >= 6

    def _next_message(self):
        if self._urgent:
            return self._urgent.popleft()
        if self._changes and not self._holding and not self._in_section:
            batch = []
            while self._changes and len(batch) < CHANGES_PER_MESSAGE:
                batch.append(self._changes.popitem(last=False)[1])
            return codec.CHANGED, {"changes": batch}
        if not self._ordered:
            return None
        message = self._ordered.popleft()
        if message[0] == codec.STATE_BEGIN:
            self._in_section = True
        elif message[0] == codec.STATE_END:
            self._in_section = self._holding = False
        return message

    def pump(self, send, byte_limit):
        """Sends whole frames until the limit is reached."""
        while byte_limit > 0:
            if not self._frames:
                message = self._next_message()
                if message is None:
                    return
                self._next_id = (self._next_id + 1) & 0x3FFF
                body = codec.encode_body(message[0], message[1])
                self._frames.extend(codec.encode_message(message[0], self._next_id, body))
            frame = self._frames.popleft()
            send(frame)
            byte_limit -= len(frame)


class PluginWatch:
    """The interesting knobs of one plugin, found bit by bit."""

    def __init__(self, guard, count):
        self.guard = guard
        self.count = count
        self.next_name = 0
        self.params = []

    def found_all(self):
        return self.next_name >= self.count or len(self.params) >= WATCHED_PLUGIN_PARAMS


class Session:
    """All state between OnInit and OnDeInit."""

    def __init__(self, fl=None, clock=time.perf_counter):
        self.fl = fl if fl is not None else caps.FlStudio()
        self.clock = clock
        self.outbox = Outbox()
        self.reassembler = codec.Reassembler()
        self.session = None             # number from Hello; None = not linked
        self.last_ping = 0.0
        self.groups = DEFAULT_GROUPS
        self.loading_since = None
        self.sets = OrderedDict()       # key -> (guard, kind, value)
        self.later_steps = {}           # pattern -> {key: entry}, for patterns not open now
        self.held_notes = {}            # note -> (channel it was played on, first start)
        self.log_times = deque()
        self.log_seen = {}
        self.bad_frames = 0
        self._forget_project()

    def _forget_project(self):
        """Drops everything we believed about the open project."""
        self.shadow = {}
        self.written = {}               # key -> (value we wrote, deadline, value before)
        self.guards = {}                # channel -> guard when its values were read
        self.known_channels = None
        self.soloed = {tag: set() for tag in _MUTE_SOLO}
        self.dirty = OrderedDict()
        self.cycle = iter(())
        self.cycle_started = float("-inf")
        self.baseline = None            # iterator over items while a baseline is sent
        self.reported = False           # nothing is watched before the first baseline
        self.fresh = []                 # values seen for the first time, not sent yet
        self.open_pattern = None
        self.watches = {}               # plugin host -> PluginWatch
        self.touched_channels = deque(maxlen=WATCHED_DIRTY_CHANNELS)
        self.position = None            # (ticks, time, playing)
        self.position_candidate = None
        self.last_loop = None
        self.outbox.forget_changes()

    # ------------------------------------------------------------ link

    def linked(self):
        return self.session is not None

    def unlink(self):
        """Stops talking until the next Hello."""
        self.release_notes()
        self.session = None
        self.sets.clear()
        self.outbox.clear()
        self.reassembler = codec.Reassembler()
        self._forget_project()

    def log(self, text):
        """At most 5 messages per 10 s, and the same one only once a minute."""
        if not self.linked():
            return
        now = self.clock()
        while self.log_times and now - self.log_times[0] > 10.0:
            self.log_times.popleft()
        if len(self.log_times) >= 5 or now - self.log_seen.get(text, -60.0) < 60.0:
            return
        if len(self.log_seen) > 64:
            self.log_seen.clear()
        self.log_seen[text] = now
        self.log_times.append(now)
        self.outbox.urgent(codec.LOG, {"text": text})

    def receive(self, data):
        """One SysEx message from the MIDI port."""
        try:
            message = self.reassembler.push(codec.decode_frame(data), self.clock())
            if message is None:
                return
            msg_type, body = message
            fields = codec.decode_body(msg_type, body)
        except codec.CodecError:
            self.bad_frames += 1
            return
        self._end_old_notes()
        self._handle(msg_type, fields)
        if self.linked():
            self._pump(BYTES_PER_MESSAGE)

    def _handle(self, msg_type, fields):
        if msg_type == codec.HELLO:
            self._hello(fields["session"])
            return
        if not self.linked():
            return
        if msg_type == codec.PING:
            self.last_ping = self.clock()
            self.outbox.urgent(codec.PONG, {"nonce": fields["nonce"]})
        elif msg_type == codec.SET:
            for change in fields["changes"]:
                self._queue_set(*change)
            if self.loading_since is None:
                self._apply_sets(self.clock() + SCAN_BUDGET)
        elif msg_type == codec.REQUEST_STATE:
            self._start_baseline()
        elif msg_type == codec.JAM:
            self._jam(*fields["event"])
        elif msg_type == codec.CONFIGURE:
            self._configure(fields["groups"])
        elif msg_type == codec.HINT:
            self.fl.hint(fields["text"])

    def _hello(self, session):
        if session != self.session:
            self.unlink()
            self.session = session
        self.last_ping = self.clock()
        self.outbox.urgent(codec.CAPABILITIES, {
            "session": session,
            "api_version": max(0, min(0xFFFF, self.fl.api_version)),
            "features": self.fl.features,
            "script_version": SCRIPT_VERSION,
            "fl_version": self.fl.fl_version(),
        })

    def _configure(self, groups):
        if groups != self.groups:
            self.groups = groups
            # Newly watched controls are not in the shadow, so they go out as state.
            self.dirty.clear()
            self.guards.clear()
            self.cycle = iter(())
            keep = self._wants_key
            self.shadow = {k: v for k, v in self.shadow.items() if keep(k)}

    def _wants_key(self, key):
        tag = key[0]
        if tag >= codec.SELECTED_PATTERN:
            return bool(self.groups & G_SELECTION)
        if tag in (codec.CHANNEL_PLUGIN, codec.MIXER_PLUGIN):
            return bool(self.groups & G_PLUGINS)
        return bool(self.groups & (1 << (tag - 1)))

    def _pump(self, byte_limit=BYTES_PER_IDLE):
        self.outbox.pump(self.fl.send, byte_limit)

    # ------------------------------------------------------------ called by FL Studio

    def idle(self):
        if not self.linked():
            return
        now = self.clock()
        if now - self.last_ping > LINK_TIMEOUT:
            self.unlink()
            return
        self._end_old_notes()
        if self.loading_since is not None:
            if now - self.loading_since < LOAD_TIMEOUT:
                self._pump()
                return
            self.loading_since = None
        self._apply_sets(now + EDIT_BUDGET)
        self._check_written(now)
        if self.baseline is not None:
            self._continue_baseline(now + EDIT_BUDGET)
        elif self.reported:
            self._notice_new_pattern()
            self._scan_transport()
            self._scan_dirty(now + EDIT_BUDGET)
            self._scan_background(self.clock() + SCAN_BUDGET)
            self._send_fresh()
        self._pump()

    def project_load(self, status):
        if status == 0:
            self.release_notes()
            self.loading_since = self.clock()
            self.sets.clear()
            self.later_steps.clear()
            self._forget_project()
            return
        self.loading_since = None
        self.later_steps.clear()
        self._forget_project()
        if self.linked():
            self.outbox.urgent(codec.PROJECT_LOADED, {})

    def refresh(self, flags):
        """FL Studio says what kind of thing changed; look there first."""
        if not self.linked() or self.loading_since is not None:
            return
        if flags & _REFRESH_MIXER:
            self._mark(("mixer", i) for i in range(self.fl.mixer_track_count()))
        if flags & _REFRESH_CHANNELS:
            self._mark(("channel", i) for i in range(self.fl.channel_count()))
        if flags & _REFRESH_STEPS:
            self._mark(("steps", i) for i in range(self.fl.channel_count()))
        if flags & _REFRESH_PATTERNS:
            self._mark([("pattern", self.fl.current_pattern())])
        if flags & _REFRESH_PLAYLIST:
            self._mark(("playlist", i) for i in range(1, self.fl.playlist_track_count() + 1))
        if flags & _REFRESH_PLUGINS:
            self._mark(self._plugin_items())

    def dirty_mixer_track(self, index):
        if not self.linked():
            return
        if index < 0:
            self.refresh(4)
        else:
            self._mark([("mixer", index)])

    def dirty_channel(self, index):
        if not self.linked():
            return
        if index < 0:
            self.refresh(4096)
            return
        self._mark([("channel", index), ("steps", index)])
        if index in self.touched_channels:
            self.touched_channels.remove(index)
        self.touched_channels.append(index)

    def _mark(self, items):
        for item in items:
            if len(self.dirty) >= MAX_DIRTY:
                return
            self.dirty[item] = True

    # ------------------------------------------------------------ remote edits

    def _reject(self, key, reason):
        self.outbox.urgent(codec.REJECTED, {"key": key, "reason": reason})

    def _queue_set(self, key, guard, kind, value):
        if key in self.sets or len(self.sets) < MAX_QUEUED_SETS:
            self.sets[key] = (guard, kind, value)
        else:
            self._reject(key, codec.FAILED)

    def _apply_sets(self, deadline):
        self._release_later_steps()
        if not self.sets or not self.fl.safe_to_edit():
            return
        while self.sets:
            key, (guard, kind, value) = self.sets.popitem(last=False)
            self._apply(key, guard, kind, value)
            if self.clock() >= deadline:
                return

    def _release_later_steps(self):
        """Steps that waited for the pattern which is open now become ordinary edits."""
        if not self.later_steps:
            return
        for key, entry in self.later_steps.pop(self.fl.current_pattern(), {}).items():
            # At most MAX_QUEUED_STEPS more; an edit that arrived since then is newer.
            self.sets.setdefault(key, entry)

    def _apply(self, key, guard, kind, value):
        if key[0] == codec.STEP and key[1] != self.fl.current_pattern():
            # FL Studio can only edit steps of the open pattern.
            if not self.fl.has(caps.F_STEPS):
                self._reject(key, codec.UNSUPPORTED)
            elif not guard:
                # The full check follows once the pattern is open; this can never pass it.
                self._reject(key, codec.GUARD_MISMATCH)
            elif (key in self.later_steps.get(key[1], ())
                  or sum(map(len, self.later_steps.values())) < MAX_QUEUED_STEPS):
                self.later_steps.setdefault(key[1], {})[key] = (guard, kind, value)
            else:
                self._reject(key, codec.FAILED)
            return
        reason = self.fl.check(key, guard, value)
        before = self.fl.read(key)
        if reason is None:
            reason = self.fl.write(key, value)
        if reason is not None:
            self._reject(key, reason)
            return
        # Remember what FL Studio made of it. FL rounds values, and that rounding must
        # not travel back as if the user had moved the control.
        self.outbox.discard(key)
        now_there = self.fl.read(key)
        self._remember(key, value if now_there is None else now_there)
        if not same_value(key, now_there, value):
            self.written[key] = (value, self.clock() + ECHO_WINDOW, before)
        else:
            self.written.pop(key, None)
        if key[0] == codec.TRANSPORT:
            self.position = None

    def _check_written(self, now):
        """Reports edits that FL Studio accepted but never carried out."""
        for key in [k for k, entry in self.written.items() if now > entry[1]]:
            value, _, before = self.written.pop(key)
            current = self.fl.read(key)
            if key == _SONG_POSITION or current is None:
                continue
            if close_enough(key, current, value):
                self._remember(key, current)
            elif same_value(key, current, before):
                self._reject(key, codec.FAILED)
            # Otherwise it moved, but only to the nearest step that this knob has.

    # ------------------------------------------------------------ noticing local edits

    def _remember(self, key, value):
        self.shadow[key] = value
        params = _MUTE_SOLO.get(key[0])
        if params and key[2] == params[1]:
            (self.soloed[key[0]].add if value else self.soloed[key[0]].discard)(key[1])

    def _guard_for(self, key):
        host = self.fl.host_of(key)
        if host is None:
            return 0
        if host[0] == "c":
            guard = self.guards.get(host[1])
            if guard is not None:
                return guard
        return self.fl.guard(host)

    def _report(self, key, value):
        if self.outbox.change(key, self._guard_for(key), codec.domain(key)[0], value):
            self.shadow[key] = value
        # Otherwise the queue is full: the old shadow value stays, so the next check
        # notices the same difference again and nothing is lost.

    def _is_frozen_mute(self, key):
        """Soloing one track mutes the others. While a solo is on, those mutes are only a
        side effect, so the state from before the solo stays in the shadow."""
        params = _MUTE_SOLO.get(key[0])
        return bool(params) and key[2] == params[0] and bool(self.soloed[key[0]])

    def _learn(self, key):
        """Reads a control for the first time and puts it on the list of state to send."""
        value = False if self._is_frozen_mute(key) else self.fl.read(key)
        if value is not None:
            self._remember(key, value)
            self.fresh.append((key, self._guard_for(key), codec.domain(key)[0], value))

    def _send_fresh(self):
        if self.fresh:
            self.outbox.section(self.fresh)
            self.fresh = []

    def _compare(self, key):
        """Reads one control and reports it if it changed since the last look."""
        if key not in self.shadow:
            self._learn(key)
            return
        value = None if self._is_frozen_mute(key) else self.fl.read(key)
        if value is None:
            return
        old = self.shadow[key]
        if same_value(key, value, old):
            return
        params = _MUTE_SOLO.get(key[0])
        if params and key[2] == params[0] and self._solo_changed(key[0]):
            return
        wrote = self.written.get(key)
        if wrote is not None:
            if close_enough(key, value, wrote[0]):
                self.written.pop(key, None)
                self._remember(key, value)
                return
            self.written.pop(key, None)
        if self._was_moved(key, value):
            self._relearn(key[0])
            return
        self._remember(key, value)
        self._report(key, value)

    def _numbers(self, tag):
        """All mixer tracks, channels or playlist tracks that exist."""
        if tag == codec.MIXER:
            return range(self.fl.mixer_track_count())
        if tag == codec.CHANNEL:
            return range(self.fl.channel_count())
        return range(1, self.fl.playlist_track_count() + 1)

    def _solo_changed(self, tag):
        """Looks for a solo click that explains a mute change; reports the solo itself."""
        before = set(self.soloed[tag])
        solo = _MUTE_SOLO[tag][1]
        for i in self._numbers(tag):
            if (tag, i, solo, 0) in self.shadow:
                self._compare((tag, i, solo, 0))
        return before != self.soloed[tag]

    def _was_moved(self, key, name):
        """A track that suddenly has another track's name was moved, not renamed."""
        if key[0] not in (codec.MIXER, codec.CHANNEL) or key[2] != _NAME_PARAM[key[0]] or not name:
            return False
        others = [i for i in self._numbers(key[0]) if i != key[1]]
        old = self.shadow.get(key)
        # Swapped or shifted: a neighbour now shows our old name, or had this name before.
        had_it = any(self.shadow.get((key[0], i, key[2], 0)) == name
                     for i in others)
        if not had_it:
            return False
        return any(self.fl.read((key[0], i, key[2], 0)) == old
                   for i in others)

    def _relearn(self, tag):
        """Positions mean something else now: read them again and report them as state."""
        related = {codec.CHANNEL: (codec.CHANNEL, codec.STEP, codec.CHANNEL_PLUGIN),
                   codec.MIXER: (codec.MIXER, codec.MIXER_PLUGIN)}[tag]
        self.shadow = {k: v for k, v in self.shadow.items() if k[0] not in related}
        self.written = {k: v for k, v in self.written.items() if k[0] not in related}
        self.soloed[tag].clear()
        self.watches.clear()
        if tag == codec.CHANNEL:
            self.guards.clear()
            self.touched_channels.clear()
        for key in self.outbox.waiting_keys():
            if key[0] in related:
                self.outbox.discard(key)
        self.fresh = [change for change in self.fresh if change[0][0] not in related]
        self.log("The order of tracks or channels changed; MixerLink read them again.")

    def _channels_changed(self, channel):
        """Detects added, removed or replaced channels before reading channel `channel`."""
        count = self.fl.channel_count()
        guard = self.fl.guard(("c", channel)) if channel < count else None
        if self.known_channels is not None and count != self.known_channels:
            self._relearn(codec.CHANNEL)
        elif guard is not None and self.guards.get(channel, guard) != guard:
            self._relearn(codec.CHANNEL)
        self.known_channels = count
        if guard is not None:
            self.guards[channel] = guard
        return channel < count

    # ------------------------------------------------------------ items

    def _item_keys(self, item):
        """The keys that belong to an item; empty when it no longer exists."""
        kind, index = item[0], item[1]
        if kind == "mixer":
            if index >= self.fl.mixer_track_count() or not self.groups & G_MIXER:
                return []
            keys = []
            for param in self.fl.params_of(codec.MIXER):
                bands = range(codec.MAX_EQ_BAND + 1) if param >= 8 else (0,)
                keys.extend((codec.MIXER, index, param, band) for band in bands)
            return keys
        if kind == "channel":
            if not self.groups & G_CHANNELS or not self._channels_changed(index):
                return []
            return [(codec.CHANNEL, index, p, 0) for p in self.fl.params_of(codec.CHANNEL)]
        if kind == "steps":
            pattern = self.fl.current_pattern()
            if (not self.groups & G_STEPS or not self.fl.has(caps.F_STEPS)
                    or not 1 <= pattern <= codec.MAX_PATTERN
                    or not self._channels_changed(index) or self.fl.is_clip_channel(index)):
                return []
            return [(codec.STEP, pattern, index, s)
                    for s in range(self.fl.pattern_steps(pattern))]
        if kind == "pattern":
            if not self.groups & G_PATTERNS or not 1 <= index <= codec.MAX_PATTERN:
                return []
            return [(codec.PATTERN, index, p, 0) for p in self.fl.params_of(codec.PATTERN)]
        if kind == "playlist":
            if not self.groups & G_PLAYLIST or not 1 <= index <= self.fl.playlist_track_count():
                return []
            return [(codec.PLAYLIST, index, p, 0) for p in self.fl.params_of(codec.PLAYLIST)]
        return []

    def _scan_item(self, item):
        if item[0] == "plugin":
            self._scan_plugin(item[1], item[2])
            return
        for key in self._item_keys(item):
            self._compare(key)

    def _all_items(self):
        for i in range(self.fl.mixer_track_count()):
            yield "mixer", i
        for i in range(self.fl.channel_count()):
            yield "channel", i
        for i in range(self.fl.channel_count()):
            yield "steps", i
        for i in sorted({self.fl.current_pattern(), *self.fl.used_patterns()}):
            yield "pattern", i
        for i in range(1, self.fl.playlist_track_count() + 1):
            yield "playlist", i

    def _may_continue(self, deadline):
        if len(self.fresh) >= MAX_FRESH:
            self._send_fresh()
        return self.clock() < deadline and not self.outbox.is_busy()

    def _notice_new_pattern(self):
        """Steps of the pattern that was just opened are the most interesting thing now."""
        pattern = self.fl.current_pattern()
        if pattern != self.open_pattern:
            self.open_pattern = pattern
            self._mark(("steps", i) for i in range(self.fl.channel_count()))

    def _scan_dirty(self, deadline):
        while self.dirty and self._may_continue(deadline):
            self._scan_item(self.dirty.popitem(last=False)[0])

    def _scan_background(self, deadline):
        while self._may_continue(deadline):
            item = next(self.cycle, None)
            if item is None:
                if self.clock() - self.cycle_started < CYCLE_PAUSE:
                    return
                self.cycle_started = self.clock()
                self.cycle = self._background_items()
                continue
            self._scan_item(item)

    def _background_items(self):
        for item in self._all_items():
            yield item
        for item in self._plugin_items():
            yield item

    # ------------------------------------------------------------ transport

    def _scan_transport(self):
        if self.groups & G_SELECTION:
            for key in _SELECTION_KEYS:
                self._compare(key)
        if not self.groups & G_TRANSPORT:
            return
        for param in self.fl.params_of(codec.TRANSPORT):
            if param != 5:
                self._compare((codec.TRANSPORT, param, 0, 0))
        if self.fl.has(caps.F_SONG_POSITION):
            self._scan_position()

    def _scan_position(self):
        """Reports jumps of the song position, never normal playback."""
        ticks = self.fl.read(_SONG_POSITION)
        playing = bool(self.fl.read((codec.TRANSPORT, 0, 0, 0)))
        if ticks is None:
            return
        now = self.clock()
        before, self.position = self.position, (ticks, now, playing)
        if before is None or before[2] != playing:
            # First look, or play/stop was pressed (stop rewinds): nothing to compare.
            self.position_candidate = None
            self.shadow[_SONG_POSITION] = ticks
            return
        if not playing:
            self._stopped_position(ticks)
            return
        song_mode = self.fl.read((codec.TRANSPORT, 2, 0, 0))
        bpm = self.fl.read((codec.TRANSPORT, 3, 0, 0)) or 120.0
        beat = self.fl.ticks_per_beat()
        moved = (now - before[1]) * bpm / 60.0 * beat
        expected = before[0] + moved
        self.shadow[_SONG_POSITION] = ticks
        if not song_mode or abs(ticks - expected) <= beat + moved * 0.25:
            return
        if ticks < before[0]:
            # Playback that runs into the end starts over. So does a loop, which shows
            # as the same jump twice in a row.
            loop = (before[0] // beat, ticks // beat)
            is_loop = loop == self.last_loop
            self.last_loop = loop
            length = self.fl.song_length()
            if is_loop or (length and expected >= length - beat):
                return
        self._report(_SONG_POSITION, ticks)

    def _stopped_position(self, ticks):
        """While the user drags the position, wait until it rests."""
        if ticks == self.shadow.get(_SONG_POSITION):
            self.position_candidate = None
            return
        if self.position_candidate is None or self.position_candidate[0] != ticks:
            self.position_candidate = (ticks, 0)
            return
        seen = self.position_candidate[1] + 1
        self.position_candidate = (ticks, seen)
        if seen >= 3:
            self.position_candidate = None
            self._report(_SONG_POSITION, ticks)

    # ------------------------------------------------------------ plugin knobs

    def _plugin_hosts(self):
        """Only plugins somebody is probably working on: selected or recently changed."""
        if not self.groups & G_PLUGINS or not self.fl.has(caps.F_PLUGIN_PARAMS):
            return []
        hosts = []
        count = self.fl.channel_count()
        for channel in [self.fl.selected_channel()] + list(self.touched_channels):
            if 0 <= channel < count and ("c", channel) not in hosts:
                hosts.append(("c", channel))
        track = self.fl.selected_mixer_track()
        if 0 <= track < self.fl.mixer_track_count():
            hosts.extend(("m", track, slot) for slot in range(codec.MAX_MIXER_SLOT + 1))
        return [h for h in hosts if self.fl.plugin_name(h)]

    def _plugin_items(self):
        hosts = self._plugin_hosts()
        for host in [h for h in self.watches if h not in hosts]:
            del self.watches[host]
            self._forget_plugin(host)
        for host in hosts:
            for start in range(0, WATCHED_PLUGIN_PARAMS, PLUGIN_PIECE):
                yield "plugin", host, start

    def _plugin_key(self, host, param):
        if host[0] == "c":
            return (codec.CHANNEL_PLUGIN, host[1], param, 0)
        return (codec.MIXER_PLUGIN, host[1], param, host[2])

    def _forget_plugin(self, host):
        """Knobs that are no longer watched must be learned afresh next time."""
        def belongs(key):
            return key == self._plugin_key(host, key[2])
        for key in [k for k in self.shadow if belongs(k)]:
            del self.shadow[key]

    def _scan_plugin(self, host, start):
        if not self.fl.plugin_name(host):
            return
        guard = self.fl.guard(host)
        watch = self.watches.get(host)
        if watch is None or watch.guard != guard:
            self._forget_plugin(host)
            watch = PluginWatch(guard, self.fl.plugin_param_count(host))
            self.watches[host] = watch
        if not watch.found_all():
            last = min(watch.count, watch.next_name + PLUGIN_PIECE)
            for param in range(watch.next_name, last):
                name = self.fl.plugin_param_name(host, param).strip()
                # VSTs list MIDI controllers and empty places as if they were knobs.
                if name and not name.startswith("MIDI"):
                    watch.params.append(param)
            watch.next_name = last
        for param in watch.params[start:start + PLUGIN_PIECE][:WATCHED_PLUGIN_PARAMS - start]:
            self._compare(self._plugin_key(host, param))

    # ------------------------------------------------------------ baseline

    def _start_baseline(self):
        if self.loading_since is not None:
            return
        self._forget_project()
        self.outbox.begin_baseline()
        self.reported = True
        self.open_pattern = self.fl.current_pattern()
        # Solos first: they explain why other tracks are muted.
        for tag, (_, solo) in _MUTE_SOLO.items():
            self.soloed[tag] = {i for i in self._numbers(tag)
                                if self.fl.read((tag, i, solo, 0))}
        if self.groups & G_TRANSPORT:
            for param in self.fl.params_of(codec.TRANSPORT):
                if param != 5:
                    self._learn((codec.TRANSPORT, param, 0, 0))
        if self.groups & G_SELECTION:
            for key in _SELECTION_KEYS:
                self._learn(key)
        self.baseline = self._all_items()

    def _continue_baseline(self, deadline):
        while self.clock() < deadline and not self.outbox.is_busy():
            item = next(self.baseline, None)
            if item is None:
                self._flush_baseline(0)
                self.outbox.ordered(codec.STATE_END, {})
                self.baseline = None
                return
            for key in self._item_keys(item):
                if key not in self.shadow:
                    self._learn(key)
            self._flush_baseline(CHANGES_PER_MESSAGE)

    def _flush_baseline(self, keep):
        while len(self.fresh) > keep:
            piece = self.fresh[:CHANGES_PER_MESSAGE]
            self.fresh = self.fresh[CHANGES_PER_MESSAGE:]
            self.outbox.ordered(codec.CHANGED, {"changes": piece})

    # ------------------------------------------------------------ live notes

    def _jam(self, kind, x, y):
        if kind == codec.ALL_NOTES_OFF:
            self.release_notes()
            return
        if not self.fl.has(caps.F_JAM):
            return
        if kind == codec.NOTE_OFF or (kind == codec.NOTE_ON and y == 0):
            self._end_note(x)
            return
        channel = self.fl.selected_channel()
        if channel < 0:
            return
        if kind == codec.NOTE_ON:
            # A repeated note keeps its first start, so it cannot last for ever.
            _, start = self.held_notes.get(x, (channel, self.clock()))
            self._end_note(x)
            self.held_notes[x] = (channel, start)
            self.fl.note(channel, x, y)
        elif kind == codec.CONTROL_CHANGE:
            if not self.fl.control_change(channel, x, y):
                self.log("The selected channel has no MIDI controllers.")
        else:
            self.log("Pitch bend is not supported by FL Studio scripts.")

    def release_notes(self):
        """No note may hang when the link ends."""
        for note in list(self.held_notes):
            self._end_note(note)

    def _end_note(self, note):
        held = self.held_notes.pop(note, None)
        if held is not None:
            self.fl.note(held[0], note, 0)

    def _end_old_notes(self):
        """The "note off" can get lost, or be forbidden after a role change."""
        limit = self.clock() - LONGEST_NOTE
        for note in [n for n, (_, start) in self.held_notes.items() if start <= limit]:
            self._end_note(note)
