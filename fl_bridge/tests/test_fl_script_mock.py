"""Tests the FL Studio script against a pretend FL Studio.

Run with FL Studio's own Python:
  "C:\\Program Files\\Image-Line\\FL Studio 2024\\Shared\\Python\\python.exe" fl_bridge\\tests\\test_fl_script_mock.py
"""

import json
import os
import random
import sys
import unittest

sys.dont_write_bytecode = True
HERE = os.path.dirname(os.path.abspath(__file__))
sys.path[:0] = [HERE, os.path.join(HERE, "..", "MixerLink")]

import ml_mock_fl

ml_mock_fl.FakeStudio().install()

import device_MixerLink as script
import ml_capabilities as caps
import ml_codec as codec
import ml_state

GOLDEN = os.path.join(HERE, "..", "..", "tests", "golden_vectors", "sysex.json")

MIX, CHAN, STEP, PAT, LIST = (codec.MIXER, codec.CHANNEL, codec.STEP, codec.PATTERN,
                              codec.PLAYLIST)
TEMPO = (codec.TRANSPORT, 3, 0, 0)
PLAYING = (codec.TRANSPORT, 0, 0, 0)


class Event:
    def __init__(self, sysex, status=0xF0):
        self.sysex = sysex
        self.status = status
        self.handled = False


class Rig:
    """The script, a pretend FL Studio, and the MixerLink side of the cable."""

    def __init__(self, **options):
        self.fl = ml_mock_fl.FakeStudio(**options)
        self.fl.install()
        self.reader = codec.Reassembler()
        self.next_id = 0
        self.start_script()

    def start_script(self):
        script.OnInit()
        script._session.clock = self.fl.clock

    def send(self, msg_type, **fields):
        self.next_id += 1
        body = codec.encode_body(msg_type, fields)
        for frame in codec.encode_message(msg_type, self.next_id, body):
            script.OnSysEx(Event(frame))

    def guard(self, key):
        """The fingerprint an honest MixerLink would send along."""
        fl = script._session.fl
        host = fl.host_of(key)
        return 0 if host is None else fl.guard(host)

    def set(self, key, value, guard=None):
        if guard is None:
            guard = self.guard(key)
        self.send(codec.SET, changes=[(key, guard, codec.domain(key)[0], value)])

    def take(self):
        """Messages the script has sent since the last call."""
        out = []
        for frame in self.fl.sent:
            message = self.reader.push(codec.decode_frame(frame), 0.0)
            if message is not None:
                out.append((message[0], codec.decode_body(*message)))
        self.fl.sent.clear()
        return out

    def run(self, seconds=1.0, ping=True):
        """Lets FL Studio idle for a while and returns everything that was sent."""
        out = []
        for i in range(int(seconds * 50)):
            self.fl.now += 0.02
            if ping and i % 50 == 0:
                self.send(codec.PING, nonce=0)
            script.OnIdle()
            out.extend(m for m in self.take() if m[0] != codec.PONG)
        return out

    def connect(self, groups=0x7F):
        self.send(codec.HELLO, session=7, app_version="test")
        self.send(codec.CONFIGURE, groups=groups)
        hello = self.take()
        self.send(codec.REQUEST_STATE)
        messages = self.run(3.0)
        return hello, messages


def split(messages):
    """Separates state (inside StateBegin..StateEnd) from edits: {key: (value, guard)}."""
    state, edits, inside = {}, {}, False
    for msg_type, fields in messages:
        if msg_type in (codec.STATE_BEGIN, codec.STATE_END):
            inside = msg_type == codec.STATE_BEGIN
        elif msg_type == codec.CHANGED:
            for key, guard, _, value in fields["changes"]:
                (state if inside else edits)[key] = (value, guard)
    return state, edits


def changes(messages):
    return {key: value for key, (value, _) in split(messages)[1].items()}


def state(messages):
    return {key: value for key, (value, _) in split(messages)[0].items()}


def guards(messages, part=1):
    return {key: guard for key, (_, guard) in split(messages)[part].items()}


def rejected(messages):
    return [(tuple(f["key"]), f["reason"]) for t, f in messages if t == codec.REJECTED]


class CodecTest(unittest.TestCase):
    def setUp(self):
        with open(GOLDEN, encoding="utf-8") as file:
            self.golden = json.load(file)

    @staticmethod
    def as_tuples(fields):
        if "changes" not in fields:
            return fields
        return {"changes": [(tuple(c["key"]), c["guard"], c["kind"], c["value"])
                            for c in fields["changes"]]}

    def test_golden_vectors_encode(self):
        self.assertGreaterEqual(len(self.golden["valid"]), 16)
        for vector in self.golden["valid"]:
            with self.subTest(vector["name"]):
                body = codec.encode_body(vector["type"], self.as_tuples(vector["fields"]))
                self.assertEqual(body.hex(), vector["body"])
                frames = codec.encode_message(vector["type"], vector["msg_id"], body)
                self.assertEqual([f.hex() for f in frames], vector["frames"])

    def test_golden_vectors_decode(self):
        for vector in self.golden["valid"]:
            with self.subTest(vector["name"]):
                reader, message = codec.Reassembler(), None
                for frame in vector["frames"]:
                    message = reader.push(codec.decode_frame(bytes.fromhex(frame)), 0.0)
                self.assertEqual(message, (vector["type"], bytes.fromhex(vector["body"])))
                fields = codec.decode_body(*message)
                self.assertEqual(fields, self.as_tuples(vector["fields"]))

    def test_golden_invalid_frames_are_refused(self):
        for vector in self.golden["invalid"]:
            with self.subTest(vector["name"]), self.assertRaises(codec.CodecError):
                codec.decode_frame(bytes.fromhex(vector["frame"]))

    def test_pure_checksum_matches_library(self):
        rng = random.Random(1)
        self.assertEqual(codec.crc32_pure(b"123456789"), 0xCBF43926)
        for _ in range(50):
            data = rng.randbytes(rng.randrange(300))
            self.assertEqual(codec.crc32_pure(data), codec.crc32(data))

    def test_random_round_trip(self):
        rng = random.Random(2)
        for _ in range(100):
            raw = rng.randbytes(rng.randrange(2000))
            reader, message = codec.Reassembler(), None
            for frame in codec.encode_message(0x10, 5, raw):
                self.assertLessEqual(len(frame), codec.MAX_FRAME)
                message = reader.push(codec.decode_frame(frame), 0.0)
            self.assertEqual(message, (0x10, raw))

    def test_fuzz_only_raises_codec_error(self):
        rng = random.Random(3)
        good = [bytes.fromhex(f) for v in self.golden["valid"] for f in v["frames"]]
        types = [v["type"] for v in self.golden["valid"]] + [0, 0x7F]
        for _ in range(20000):
            frame = bytearray(rng.choice(good))
            for _ in range(rng.randrange(1, 4)):
                frame[rng.randrange(len(frame))] = rng.randrange(256)
            for call in (lambda: codec.decode_frame(bytes(frame)),
                         lambda: codec.decode_frame(rng.randbytes(rng.randrange(40))),
                         lambda: codec.decode_body(rng.choice(types),
                                                   rng.randbytes(rng.randrange(60)))):
                try:
                    call()
                except codec.CodecError:
                    pass

    def test_lost_and_late_frames(self):
        frames = [codec.decode_frame(f) for f in codec.encode_message(1, 5, b"x" * 500)]
        reader = codec.Reassembler()
        self.assertIsNone(reader.push(frames[0], 0.0))
        self.assertIsNone(reader.push(frames[2], 0.0))
        self.assertIsNone(reader.push(frames[0], 0.0))
        self.assertIsNone(reader.push(frames[1], 9.0))
        self.assertEqual(reader.dropped, 2)

    def test_values_are_checked_again(self):
        key = (MIX, 1, 0, 0)
        self.assertEqual(codec.sanitize(key, codec.FLOAT, 7.0), 1.0)
        for bad in (float("nan"), float("inf")):
            with self.assertRaises(codec.CodecError):
                codec.sanitize(key, codec.FLOAT, bad)
        with self.assertRaises(codec.CodecError):
            codec.sanitize(key, codec.BOOL, True)
        for bad_key in ((MIX, 127, 0, 0), (MIX, 1, 8, 3), (STEP, 0, 0, 0), (LIST, 0, 0, 0),
                        (codec.CHANNEL_PLUGIN, 0, 4240, 0), (99, 0, 0, 0)):
            with self.assertRaises(codec.CodecError):
                codec.domain(bad_key)


class ScriptTest(unittest.TestCase):
    def test_header_is_what_fl_studio_expects(self):
        with open(script.__file__, encoding="utf-8") as file:
            first, second = file.readline(), file.readline()
        self.assertEqual(first, "# name=MixerLink\n")
        self.assertEqual(second, "# supportedDevices=MixerLink-ToFL\n")

    def test_handshake_and_baseline(self):
        rig = Rig()
        rig.fl.tracks[5].volume = 0.5
        rig.fl.channels[0].steps = {1: {0, 4, 20}}
        rig.fl.patterns = {3: ["Drop", 0xFF]}
        hello, messages = rig.connect()
        self.assertEqual(hello[0][0], codec.CAPABILITIES)
        self.assertEqual(hello[0][1]["session"], 7)
        self.assertEqual(hello[0][1]["features"], 0x1FFFF)
        self.assertEqual(messages[0][0], codec.STATE_BEGIN)
        self.assertEqual([t for t, _ in messages if t != codec.CHANGED],
                         [codec.STATE_BEGIN, codec.STATE_END])
        self.assertEqual(messages[-1][0], codec.STATE_END)
        found = state(messages)
        self.assertEqual(found[TEMPO], 130.0)
        self.assertNotIn((codec.TRANSPORT, 5, 0, 0), found)
        # Untouched controls are there too: 126 mixer tracks with 8 values and 9 for the EQ.
        self.assertEqual(sum(k[0] == MIX for k in found), 126 * 17)
        self.assertEqual(found[(MIX, 5, 0, 0)], 0.5)
        self.assertAlmostEqual(found[(MIX, 6, 0, 0)], 0.8, places=5)
        self.assertEqual(sum(k[0] == LIST for k in found), 500 * 4)
        self.assertEqual({k[1] for k in found if k[0] == PAT}, {1, 3})
        steps = {k[3] for k, v in found.items() if k[0] == STEP and v}
        self.assertEqual(steps, {0, 4, 20})
        self.assertEqual(sum(k[0] == STEP for k in found), 4 * 64)
        self.assertEqual(guards(messages, 0)[(CHAN, 0, 0, 0)], codec.crc32(b"0|"))
        self.assertEqual(guards(messages, 0)[(CHAN, 3, 0, 0)], codec.crc32(b"2|serum"))
        self.assertEqual(rig.run(2.0), [])

    def test_edits_during_the_baseline_follow_after_it(self):
        rig = Rig()
        rig.send(codec.HELLO, session=7, app_version="test")
        rig.send(codec.REQUEST_STATE)
        first = rig.run(0.2)
        self.assertNotIn(codec.STATE_END, [t for t, _ in first])
        rig.fl.tracks[1].volume = 0.25          # was already sent
        rig.fl.playlist[499].name = "Late"      # not yet
        messages = first + rig.run(4.0)
        end = [t for t, _ in messages].index(codec.STATE_END)
        self.assertEqual(state(messages[:end])[(LIST, 500, 2, 0)], "Late")
        self.assertEqual(changes(messages[end:]), {(MIX, 1, 0, 0): 0.25})

    def test_a_newly_opened_pattern_is_state(self):
        rig = Rig()
        rig.fl.channels[1].steps = {2: {3}}
        rig.connect()
        rig.fl.pattern = 2
        messages = rig.run(1.0)
        found = state(messages)
        self.assertEqual(changes(messages), {})
        self.assertEqual(sum(k[0] == STEP for k in found), 4 * 64)
        self.assertEqual([k for k, v in found.items() if v is True], [(STEP, 2, 1, 3)])
        # The first message of such a section marks it as an addition.
        self.assertEqual(messages[0][0], codec.STATE_BEGIN)
        self.assertEqual(messages[1], (codec.CHANGED, {"changes": []}))
        rig.fl.pattern = 1
        self.assertEqual(rig.run(1.0), [])
        rig.fl.pattern = 2
        rig.fl.channels[1].steps[2].add(4)
        messages = rig.run(1.0)
        self.assertEqual((state(messages), changes(messages)), ({}, {(STEP, 2, 1, 4): True}))

    def test_a_group_that_is_switched_on_is_state(self):
        rig = Rig()
        _, messages = rig.connect(groups=ml_state.G_TRANSPORT)
        self.assertEqual({k[0] for k in state(messages)}, {codec.TRANSPORT})
        rig.send(codec.CONFIGURE, groups=ml_state.G_TRANSPORT | ml_state.G_CHANNELS)
        messages = rig.run(1.0)
        self.assertEqual(changes(messages), {})
        self.assertEqual({k[0] for k in state(messages)}, {CHAN})

    def test_local_edits_are_reported_once(self):
        rig = Rig()
        rig.connect()
        rig.fl.tracks[9].volume = 0.25          # an untouched track, no callback
        rig.fl.channels[1].pan = -0.5
        rig.fl.channels[1].steps[1] = {7}
        rig.fl.playlist[2].name = "Vocals"
        rig.fl.tempo = 150.0
        rig.fl.tracks[4].color = 0x112233
        script.OnDirtyMixerTrack(9)
        got = rig.run(1.0)
        self.assertEqual(changes(got), {
            (MIX, 9, 0, 0): 0.25, (CHAN, 1, 1, 0): -0.5, (STEP, 1, 1, 7): True,
            (LIST, 3, 2, 0): "Vocals", TEMPO: 150.0, (MIX, 4, 7, 0): 0x112233})
        self.assertEqual(rig.run(1.0), [])

    def test_sets_are_applied_and_not_echoed(self):
        rig = Rig()
        rig.connect()
        rig.fl.quantum = 0.01
        rig.set((MIX, 3, 0, 0), 0.3333)
        rig.set((CHAN, 1, 0, 0), 0.6666)
        rig.set(TEMPO, 144.5)
        rig.set((CHAN, 0, 7, 0), 12)
        rig.set((MIX, 3, 6, 0), "Bass")
        rig.set((MIX, 3, 8, 2), 0.75)
        rig.set((STEP, 1, 0, 3), True)
        rig.set((codec.CHANNEL_PLUGIN, 2, 5, 0), 0.9)
        rig.set((codec.TRANSPORT, 4, 0, 0), True)
        self.assertEqual(rig.run(3.0), [])
        self.assertAlmostEqual(rig.fl.tracks[3].volume, 0.33)
        self.assertAlmostEqual(rig.fl.channels[1].volume, 0.67)
        self.assertEqual(rig.fl.tempo, 144.5)
        self.assertEqual(rig.fl.channels[0].target, 12)
        self.assertEqual(rig.fl.tracks[3].name, "Bass")
        self.assertEqual(rig.fl.tracks[3].eq["Gain"][2], 0.75)
        self.assertEqual(rig.fl.channels[0].steps, {1: {3}})
        self.assertAlmostEqual(rig.fl.channels[2].params[5], 0.9, places=5)
        self.assertTrue(rig.fl.metronome)
        # A real edit afterwards is still seen.
        rig.fl.tracks[3].volume = 0.5
        self.assertEqual(changes(rig.run(1.0)), {(MIX, 3, 0, 0): 0.5})

    def test_toggle_functions_are_pressed_only_when_needed(self):
        rig = Rig()
        rig.connect()
        for _ in range(2):
            rig.set((MIX, 2, 4, 0), True)
            rig.set(PLAYING, True)
            rig.set((codec.TRANSPORT, 2, 0, 0), True)
        self.assertEqual(rig.fl.presses, ["arm", "playing", "song_mode"])
        self.assertTrue(rig.fl.playing)
        rig.set(PLAYING, False)
        self.assertFalse(rig.fl.playing)

    def test_late_effect_of_a_write_is_an_echo_too(self):
        rig = Rig()
        rig.connect()
        real = script._session.fl.write
        script._session.fl.write = lambda key, value: None      # FL says yes, does nothing yet
        rig.set((MIX, 3, 0, 0), 0.4)
        rig.run(0.1)
        rig.fl.tracks[3].volume = 0.401
        self.assertEqual(rig.run(2.0), [])
        # And if it never happens, MixerLink is told.
        rig.set((MIX, 3, 0, 0), 0.9)
        self.assertEqual(rejected(rig.run(2.0)), [((MIX, 3, 0, 0), codec.FAILED)])
        script._session.fl.write = real

    def test_guards(self):
        rig = Rig()
        rig.connect()
        serum = codec.crc32(b"2|serum")
        key = (codec.CHANNEL_PLUGIN, 3, 0, 0)
        rig.set(key, 0.1, serum)
        self.assertAlmostEqual(rig.fl.channels[3].params[0], 0.1, places=5)
        rig.set(key, 0.2, serum ^ 1)
        rig.set((STEP, 1, 3, 0), True, 5)
        self.assertEqual(rejected(rig.run(0.1)), [(key, codec.GUARD_MISMATCH),
                                                  ((STEP, 1, 3, 0), codec.GUARD_MISMATCH)])
        rig.fl.tracks[2].slots[4] = ["Fruity Limiter", [0.5] * 10]
        slot = (codec.MIXER_PLUGIN, 2, 3, 4)
        rig.set(slot, 0.7, codec.crc32(b"fx|fruity limiter"))
        rig.set((codec.MIXER_PLUGIN, 2, 3, 5), 0.7)
        self.assertAlmostEqual(rig.fl.tracks[2].slots[4][1][3], 0.7, places=5)
        self.assertEqual(rejected(rig.run(0.1)),
                         [((codec.MIXER_PLUGIN, 2, 3, 5), codec.OUT_OF_RANGE)])

    def test_a_knob_with_steps_is_not_reported_as_failed(self):
        rig = Rig()
        rig.fl.knob_steps = 7
        rig.fl.tracks[2].slots[4] = ["Fruity Limiter", [0.0] * 10]
        rig.connect()
        slot = (codec.MIXER_PLUGIN, 2, 3, 4)
        rig.set(slot, 0.4)
        messages = rig.run(2.0)
        self.assertAlmostEqual(rig.fl.tracks[2].slots[4][1][3], 3 / 7)
        self.assertEqual((rejected(messages), changes(messages)), ([], {}))

    def test_a_missing_guard_is_refused(self):
        """SA-10: guard 0 must not mean "do not check"."""
        rig = Rig()
        rig.fl.tracks[2].slots[4] = ["Fruity Limiter", [0.5] * 10]
        _, messages = rig.connect()
        # Everything that belongs to a channel is reported with a real fingerprint, also
        # samplers, which have no plugin.
        for key, guard in guards(messages, 0).items():
            self.assertEqual(guard != 0, key[0] in (CHAN, STEP), key)
        keys = [(CHAN, 0, 0, 0), (CHAN, 3, 5, 0), (STEP, 1, 0, 3), (STEP, 2, 0, 3),
                (codec.CHANNEL_PLUGIN, 3, 0, 0), (codec.MIXER_PLUGIN, 2, 3, 4)]
        values = [0.1, "Mine", True, True, 0.1, 0.1]
        for key, value in zip(keys, values):
            rig.set(key, value, guard=0)
        self.assertEqual(rejected(rig.run(0.5)), [(k, codec.GUARD_MISMATCH) for k in keys])
        self.assertEqual(rig.fl.channels[0].volume, 0.78125)
        self.assertEqual(rig.fl.channels[3].params[0], 0.5)
        rig.fl.pattern = 2
        rig.run(0.5)
        self.assertEqual(rig.fl.channels[0].steps.get(2, set()), set())
        # The same edits with the right fingerprint are made.
        for key, value in zip(keys, values):
            rig.set(key, value)
        self.assertEqual(rejected(rig.run(0.5)), [])
        self.assertAlmostEqual(rig.fl.channels[0].volume, 0.1, places=5)
        self.assertAlmostEqual(rig.fl.tracks[2].slots[4][1][3], 0.1, places=5)

    def test_a_fingerprint_is_never_zero(self):
        rig = Rig()
        real, codec.crc32 = codec.crc32, lambda data: 0
        try:
            self.assertNotEqual(script._session.fl.guard(("c", 0)), 0)
        finally:
            codec.crc32 = real

    def test_missing_things_are_out_of_range(self):
        rig = Rig()
        rig.connect()
        keys = [(CHAN, 50, 0, 0), (STEP, 1, 50, 0), (codec.CHANNEL_PLUGIN, 0, 0, 0)]
        for key in keys:
            rig.set(key, True if key[0] == STEP else 0.5)
        self.assertEqual(rejected(rig.run(0.1)), [(k, codec.OUT_OF_RANGE) for k in keys])

    def test_steps_wait_for_their_pattern(self):
        rig = Rig()
        rig.connect()
        rig.set((STEP, 2, 0, 5), True)
        rig.set((STEP, 2, 0, 6), True)
        rig.set((STEP, 2, 0, 6), False)
        self.assertEqual(rig.run(0.5), [])
        self.assertEqual(rig.fl.channels[0].steps.get(2, set()), set())
        rig.fl.pattern = 2
        messages = rig.run(1.0)
        self.assertEqual(changes(messages), {})
        self.assertEqual(rejected(messages), [])
        self.assertEqual(rig.fl.channels[0].steps[2], {5})

    def test_step_queue_is_bounded(self):
        rig = Rig()
        rig.connect()
        keys = [(STEP, 2 + i // 512, 0, i % 512) for i in range(ml_state.MAX_QUEUED_STEPS + 10)]
        guard = rig.guard(keys[0])
        for start in range(0, len(keys), 100):
            rig.send(codec.SET, changes=[(k, guard, codec.BOOL, True) for k in keys[start:start + 100]])
            script.OnIdle()
        got = rejected(rig.take() + rig.run(1.0))
        self.assertEqual(len(got), 10)
        waiting = sum(map(len, script._session.later_steps.values()))
        self.assertEqual(waiting, ml_state.MAX_QUEUED_STEPS)

    def test_solo_does_not_report_the_mutes_it_causes(self):
        rig = Rig()
        rig.connect()
        solo = rig.fl._solo
        solo(rig.fl.tracks, 8, 1)
        self.assertEqual(changes(rig.run(1.0)), {(MIX, 8, 3, 0): True})
        solo(rig.fl.tracks, 8, 0)
        self.assertEqual(changes(rig.run(1.0)), {(MIX, 8, 3, 0): False})
        rig.set((CHAN, 1, 4, 0), True)
        self.assertEqual(rig.run(1.0), [])
        self.assertTrue(rig.fl.channels[0].muted)

    def test_song_position_reports_jumps_only(self):
        rig = Rig()
        rig.fl.song_mode = True
        rig.connect()
        position = (codec.TRANSPORT, 5, 0, 0)
        rig.fl.position = 960
        self.assertEqual(changes(rig.run(0.5)), {position: 960})
        rig.fl.playing = True
        self.assertEqual(changes(rig.run(0.1)), {PLAYING: True})

        def play(seconds):
            out = []
            for _ in range(int(seconds * 50)):
                rig.fl.position += int(0.02 * 130 / 60 * 96)
                out += rig.run(0.02, ping=False)
            return changes(out)
        self.assertEqual(play(2.0), {})
        rig.fl.position += 96 * 16
        self.assertEqual(list(play(1.0)), [position])
        rig.set(position, 0)
        self.assertEqual(play(0.5), {})

    def test_moved_deleted_and_replaced_channels_are_not_edits(self):
        rig = Rig()
        for i, channel in enumerate(rig.fl.channels):
            channel.volume = 0.1 * (i + 1)
        rig.connect()

        def quiet():
            messages = rig.run(1.5)
            self.assertIn((CHAN, 0, 0, 0), state(messages))    # read again, sent as state
            return changes(messages)
        rig.fl.channels[0], rig.fl.channels[1] = rig.fl.channels[1], rig.fl.channels[0]
        self.assertEqual(quiet(), {})
        del rig.fl.channels[0]
        self.assertEqual(quiet(), {})
        rig.fl.channels[1].plugin = "Sytrus"
        rig.fl.channels[1].volume = 0.99
        self.assertEqual(quiet(), {})
        rig.fl.channels[1].volume = 0.5
        self.assertEqual(changes(rig.run(1.0)), {(CHAN, 1, 0, 0): 0.5})
        rig.fl.channels[0].name = "Snare"
        self.assertEqual(changes(rig.run(1.0)), {(CHAN, 0, 5, 0): "Snare"})

    def test_plugin_knobs_of_the_selected_channel(self):
        rig = Rig()
        rig.fl.selected_channel = 3
        rig.connect()
        rig.run(3.0)
        rig.fl.channels[3].params[100] = 0.8
        rig.fl.channels[3].params[4100] = 0.8      # a MIDI controller, not a knob
        rig.fl.channels[2].params[1] = 0.8         # not selected
        got = rig.run(1.0)
        self.assertEqual({k: round(v, 5) for k, v in changes(got).items()},
                         {(codec.CHANNEL_PLUGIN, 3, 100, 0): 0.8})
        self.assertEqual(set(guards(got).values()), {codec.crc32(b"2|serum")})

    def test_opening_a_project(self):
        rig = Rig()
        rig.connect()
        rig.set((STEP, 5, 0, 0), True)
        rig.fl.safe = False
        rig.set((MIX, 1, 0, 0), 0.1)
        script.OnProjectLoad(0)
        rig.fl.new_project()
        rig.fl.tracks[1].volume = 0.66
        rig.fl.tempo = 90.0
        rig.fl.safe = True
        self.assertEqual(rig.run(0.5), [])
        script.OnProjectLoad(100)
        self.assertEqual(rig.run(2.0), [(codec.PROJECT_LOADED, {})])
        self.assertEqual(rig.fl.tracks[1].volume, 0.66)
        rig.fl.tracks[2].volume = 0.4       # nothing is reported before the new baseline
        self.assertEqual(rig.run(0.5), [])
        rig.send(codec.REQUEST_STATE)
        self.assertEqual(state(rig.run(2.0))[TEMPO], 90.0)

    def test_unsafe_moments_delay_edits(self):
        rig = Rig()
        rig.connect()
        rig.fl.safe = False
        rig.set((MIX, 1, 0, 0), 0.1)
        rig.set((MIX, 1, 0, 0), 0.2)
        rig.run(0.5)
        self.assertEqual(rig.fl.tracks[1].volume, 0.8)
        rig.fl.safe = True
        self.assertEqual(rig.run(0.5), [])
        self.assertAlmostEqual(rig.fl.tracks[1].volume, 0.2, places=5)

    def test_silence_mutes_the_script_and_releases_notes(self):
        rig = Rig()
        rig.connect()
        rig.send(codec.JAM, event=[codec.NOTE_ON, 60, 100])
        rig.fl.selected_channel = 2
        rig.send(codec.JAM, event=[codec.NOTE_ON, 62, 90])
        rig.send(codec.JAM, event=[codec.NOTE_OFF, 62, 0])
        self.assertEqual(rig.fl.notes, [(0, 60, 100), (2, 62, 90), (2, 62, 0)])
        rig.run(6.0, ping=False)
        self.assertEqual(rig.fl.notes[-1], (0, 60, 0))
        rig.fl.tracks[1].volume = 0.1
        rig.set((MIX, 2, 0, 0), 0.1)
        self.assertEqual(rig.run(1.0), [])
        self.assertEqual(rig.fl.tracks[2].volume, 0.8)
        hello, _ = rig.connect()
        self.assertEqual(hello[0][0], codec.CAPABILITIES)

    def test_every_note_ends_by_itself(self):
        """SA-11: a lost or forbidden "note off" must not leave a note sounding."""
        rig = Rig()
        rig.connect()
        rig.send(codec.JAM, event=[codec.NOTE_ON, 60, 100])
        for _ in range(28):
            rig.run(1.0)
            # Playing the same note again must not buy it more time.
            rig.send(codec.JAM, event=[codec.NOTE_ON, 60, 100])
        rig.send(codec.JAM, event=[codec.NOTE_ON, 61, 100])
        self.assertEqual(set(script._session.held_notes), {60, 61})
        rig.run(3.0)
        self.assertEqual(rig.fl.notes[-1], (0, 60, 0))
        self.assertEqual(set(script._session.held_notes), {61})
        rig.run(28.0)
        self.assertEqual(rig.fl.notes[-1], (0, 61, 0))
        self.assertEqual(script._session.held_notes, {})
        # Also while OnIdle is not called, as long as messages arrive.
        rig.send(codec.JAM, event=[codec.NOTE_ON, 62, 100])
        rig.fl.now += ml_state.LONGEST_NOTE + 1
        rig.send(codec.PING, nonce=1)
        self.assertEqual(rig.fl.notes[-1], (0, 62, 0))

    def test_midi_controllers_reach_a_vst(self):
        rig = Rig()
        rig.connect()
        rig.fl.selected_channel = 3
        rig.send(codec.JAM, event=[codec.CONTROL_CHANGE, 1, 127])
        self.assertEqual(rig.fl.channels[3].params[4097], 1.0)
        rig.fl.selected_channel = 0
        rig.send(codec.JAM, event=[codec.CONTROL_CHANGE, 1, 127])
        rig.send(codec.JAM, event=[codec.PITCH_BEND, 0, 64])
        self.assertEqual([t for t, _ in rig.run(0.1)], [codec.LOG, codec.LOG])

    def test_reinit(self):
        rig = Rig()
        rig.connect()
        rig.send(codec.JAM, event=[codec.NOTE_ON, 60, 100])
        script.OnDeInit()
        self.assertEqual(rig.fl.notes[-1], (0, 60, 0))
        script.OnIdle()
        script.OnSysEx(Event(b"\xf0\xf7"))
        script.OnDeInit()
        rig.start_script()
        _, messages = rig.connect()
        self.assertEqual(messages[-1][0], codec.STATE_END)

    def test_other_midi_is_blocked_and_bare_sysex_accepted(self):
        rig = Rig()
        note = Event(None, status=0x90)
        script.OnMidiMsg(note)
        self.assertTrue(note.handled)
        frame = codec.encode_message(
            codec.HELLO, 1, codec.encode_body(codec.HELLO, {"session": 3, "app_version": "x"}))[0]
        script.OnSysEx(Event(frame[1:-1]))
        self.assertEqual(rig.take()[0][1]["session"], 3)

    def test_old_fl_studio(self):
        missing = ("mixer.setCurrentTempo", "general.safeToEdit", "patterns.isPatternDefault",
                   "patterns.getPatternLength", "channels.setTargetFxTrack", "general.getRecPPQ",
                   "transport.getSongLength", "device.isAssigned", "ui.isMetronomeEnabled")
        rig = Rig(api_version=20, without=missing)
        hello, messages = rig.connect()
        features = hello[0][1]["features"]
        self.assertEqual(hello[0][1]["api_version"], 20)
        self.assertFalse(features & (caps.F_CHANNEL_ROUTING | caps.F_MIXER_EQ
                                     | caps.F_METRONOME | caps.F_SAFE_TO_EDIT))
        self.assertTrue(features & caps.F_TEMPO_WRITE)
        self.assertEqual(state(messages)[(CHAN, 3, 5, 0)], "Serum")
        rig.set(TEMPO, 99.0)
        rig.set((CHAN, 1, 3, 0), True)
        rig.set((CHAN, 1, 3, 0), True)
        rig.set((CHAN, 1, 7, 0), 3)
        self.assertEqual(rejected(rig.run(2.0)), [((CHAN, 1, 7, 0), codec.UNSUPPORTED)])
        self.assertEqual(rig.fl.tempo, 99.0)
        self.assertTrue(rig.fl.channels[1].muted)
        # These old functions do not know the pickup argument.
        rig.set((MIX, 3, 0, 0), 0.25)
        rig.set((codec.CHANNEL_PLUGIN, 3, 0, 0), 0.75)
        self.assertEqual(rejected(rig.run(2.0)), [])
        self.assertEqual(rig.fl.tracks[3].volume, 0.25)
        self.assertEqual(rig.fl.channels[3].params[0], 0.75)
        # Channel numbers would be wrong while a group filter hides some, so nothing happens.
        rig.fl.hidden_channels = 2
        rig.set((CHAN, 0, 0, 0), 0.1)
        self.assertEqual(rejected(rig.run(1.0)), [((CHAN, 0, 0, 0), codec.OUT_OF_RANGE)])

    def test_pitch_works_despite_the_bug_in_fl_studio(self):
        pitch = (CHAN, 1, 2, 0)
        rig = Rig()
        rig.fl.pitch_bug = True
        rig.fl.channels[1].pitch = 0.25
        self.assertEqual(state(rig.connect()[1])[pitch], 0.25)
        rig.set(pitch, 0.5)
        self.assertEqual(rejected(rig.run(2.0)), [])
        self.assertEqual(rig.fl.channels[1].pitch, 0.5)
        rig.fl.channels[1].pitch = -0.5
        self.assertEqual(changes(rig.run(2.0)), {pitch: -0.5})
        # The only call that works would now read another channel, so nothing is reported.
        rig.fl.hidden_channels = 1
        rig.fl.channels[2].pitch = 0.75
        self.assertEqual(changes(rig.run(2.0)), {})

    def test_almost_nothing_available(self):
        names = [n + "." + f for n, functions in ml_mock_fl.FakeStudio()._build().items()
                 for f in functions if n not in ("device", "midi")]
        rig = Rig(without=names)
        hello, messages = rig.connect(groups=0xFF)
        self.assertEqual(hello[0][1]["features"], 0)
        self.assertEqual([t for t, _ in messages], [codec.STATE_BEGIN, codec.STATE_END])
        script.OnRefresh(0xFFFF)
        rig.set((MIX, 0, 0, 0), 0.5)
        self.assertEqual(rejected(rig.run(0.5)), [((MIX, 0, 0, 0), codec.UNSUPPORTED)])

    def test_time_and_byte_budget(self):
        rig = Rig()
        rig.fl.channels.extend(ml_mock_fl.Channel("C%d" % i) for i in range(100))
        rig.connect()
        rig.run(5.0)
        rig.fl.call_cost = 0.000005        # a slow computer: 5 microseconds per call
        for i in range(1, 125):
            rig.fl.tracks[i].volume = 0.1
        script.OnRefresh(0xFFFF)
        worst_time, worst_bytes, got = 0.0, 0, []
        for i in range(300):
            if i % 50 == 0:
                rig.send(codec.PING, nonce=0)
                rig.take()
            start = rig.fl.now
            script.OnIdle()
            worst_time = max(worst_time, rig.fl.now - start)
            worst_bytes = max(worst_bytes, sum(map(len, rig.fl.sent)))
            got += rig.take()
            rig.fl.now += 0.02
        self.assertLess(worst_time, 0.008)
        self.assertLessEqual(worst_bytes, ml_state.BYTES_PER_IDLE + codec.MAX_FRAME)
        self.assertEqual(len(changes(got)), 124)

    def test_errors_never_reach_fl_studio(self):
        rig = Rig()
        rig.connect()

        def broken(*_args):
            raise RuntimeError("secret detail")
        for name in ("params_of", "current_pattern", "mixer_track_count"):
            setattr(script._session.fl, name, broken)
        for _ in range(100):
            script.OnIdle()
        script.OnRefresh(4)
        script.OnDirtyChannel(1, 2)
        script.OnDirtyMixerTrack(-1)
        script.OnSysEx(Event(None))
        rig.set((MIX, 1, 0, 0), 0.5)
        logs = [f["text"] for t, f in rig.take() if t == codec.LOG]
        self.assertTrue(1 <= len(logs) <= 5)
        self.assertNotIn("secret", " ".join(logs))

    def test_random_messages_never_break_the_script(self):
        rig = Rig()
        rig.connect(groups=0xFF)
        rng = random.Random(4)
        for i in range(3000):
            tag = rng.randrange(1, 12)
            key = (tag, rng.randrange(130), rng.randrange(12), rng.randrange(4))
            try:
                kind = codec.domain(key)[0]
            except codec.CodecError:
                continue
            value = {codec.BOOL: rng.random() < 0.5, codec.FLOAT: rng.uniform(-2, 2),
                     codec.INT: rng.randrange(-5, 2000), codec.TEXT: "n%d" % rng.randrange(9),
                     codec.COLOR: rng.randrange(1 << 24)}[kind]
            rig.set(key, value, rng.choice((None, None, 0, 123)))
            if i % 20 == 0:
                script.OnRefresh(rng.randrange(1 << 17))
                rig.send(codec.PING, nonce=i)
                rig.fl.now += 0.02
                script.OnIdle()
        messages = rig.take() + rig.run(2.0)
        self.assertEqual([m for m in messages if m[0] == codec.LOG
                          and "order of tracks" not in m[1]["text"]], [])


if __name__ == "__main__":
    unittest.main()
