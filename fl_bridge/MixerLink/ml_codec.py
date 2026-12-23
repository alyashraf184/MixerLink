"""MixerLink message format (Python side).

Turns messages into MIDI SysEx frames and back. The Rust twin lives in
crates/mixerlink-proto/src/sysex.rs and bridge.rs; both are tested against
tests/golden_vectors/sysex.json, so change them together.

This file knows nothing about FL Studio, which makes it easy to test.
"""

import struct

ML_FILE_VERSION = "0.1.0"

# --- limits (mirror of proto/src/limits.rs) ---
CHUNK_RAW = 168
MAX_FRAME = 256
MAX_MESSAGE = 16 * 1024
MAX_CHANGES = 128
REASSEMBLY_TIMEOUT = 2.0

MAX_MIXER_TRACK = 126
MAX_CHANNEL = 999
MAX_PATTERN = 999
MAX_STEP = 511
MAX_PLAYLIST_TRACK = 500
MAX_MIXER_SLOT = 9
MAX_PLUGIN_PARAM = 4239
MAX_EQ_BAND = 2
MIN_BPM = 10.0
MAX_BPM = 522.0
MAX_LABEL = 64
MAX_TEXT = 200

# --- message types ---
HELLO = 0x01
PING = 0x02
SET = 0x10
REQUEST_STATE = 0x11
JAM = 0x12
CONFIGURE = 0x13
HINT = 0x14
CAPABILITIES = 0x41
PONG = 0x42
CHANGED = 0x50
STATE_BEGIN = 0x51
STATE_END = 0x52
REJECTED = 0x53
PROJECT_LOADED = 0x54
LOG = 0x7E

# --- first number of a key: which part of FL Studio ---
TRANSPORT = 1
MIXER = 2
CHANNEL = 3
STEP = 4
PATTERN = 5
PLAYLIST = 6
CHANNEL_PLUGIN = 7
MIXER_PLUGIN = 8
SELECTED_PATTERN = 9
SELECTED_CHANNEL = 10
SELECTED_TRACK = 11

# --- value kinds ---
BOOL = 1
FLOAT = 2
INT = 3
TEXT = 4
COLOR = 5

# --- jam events ---
NOTE_ON = 0
NOTE_OFF = 1
CONTROL_CHANGE = 2
PITCH_BEND = 3
ALL_NOTES_OFF = 4

# --- reasons for refusing a change ---
GUARD_MISMATCH = 0
OUT_OF_RANGE = 1
UNSUPPORTED = 2
FAILED = 3

_HEADER = b"\xf0\x7dMLK"
_VERSION = 1


class CodecError(Exception):
    """The bytes are not a valid MixerLink message."""


# ---------------------------------------------------------------- checksum

def _make_crc_table():
    table = []
    for n in range(256):
        for _ in range(8):
            n = (n >> 1) ^ 0xEDB88320 if n & 1 else n >> 1
        table.append(n)
    return table


_CRC_TABLE = _make_crc_table()


def crc32_pure(data):
    """CRC-32 (IEEE) without any library, in case FL's Python lacks zlib."""
    crc = 0xFFFFFFFF
    for byte in data:
        crc = (crc >> 8) ^ _CRC_TABLE[(crc ^ byte) & 0xFF]
    return crc ^ 0xFFFFFFFF


try:
    from binascii import crc32 as _fast_crc32

    def crc32(data):
        return _fast_crc32(data) & 0xFFFFFFFF
except ImportError:
    crc32 = crc32_pure


# ---------------------------------------------------------------- 7-bit packing

def pack7(raw):
    out = bytearray()
    for start in range(0, len(raw), 7):
        group = raw[start:start + 7]
        high = 0
        for i, byte in enumerate(group):
            high |= (byte >> 7) << i
        out.append(high)
        out.extend(byte & 0x7F for byte in group)
    return bytes(out)


def unpack7(packed):
    out = bytearray()
    for start in range(0, len(packed), 8):
        high = packed[start]
        low = packed[start + 1:start + 8]
        if not low or high >> len(low):
            raise CodecError("bad packing")
        for i, byte in enumerate(low):
            out.append(byte | (((high >> i) & 1) << 7))
    return bytes(out)


# ---------------------------------------------------------------- frames

def _u14(value):
    return bytes((value & 0x7F, (value >> 7) & 0x7F))


def _crc_groups(data):
    crc = crc32(data)
    return bytes((crc >> (7 * i)) & 0x7F for i in range(5))


def encode_message(msg_type, msg_id, raw):
    """Splits one message into complete F0..F7 frames."""
    if len(raw) > MAX_MESSAGE or not 0 <= msg_type < 0x80 or not 0 <= msg_id < 0x4000:
        raise CodecError("cannot encode")
    total = max(1, (len(raw) + CHUNK_RAW - 1) // CHUNK_RAW)
    frames = []
    for index in range(total):
        packed = pack7(raw[index * CHUNK_RAW:(index + 1) * CHUNK_RAW])
        covered = (bytes((_VERSION, msg_type)) + _u14(msg_id) + _u14(index)
                   + _u14(total) + _u14(len(packed)) + packed)
        frames.append(_HEADER + covered + _crc_groups(covered) + b"\xf7")
    return frames


def decode_frame(data):
    """Returns (type, msg_id, index, total, payload) or raises CodecError."""
    if len(data) > MAX_FRAME:
        raise CodecError("too long")
    if data[:5] != _HEADER:
        raise CodecError("not ours")
    if data[-1] != 0xF7 or len(data) < 21:
        raise CodecError("truncated")
    body = data[5:-1]
    if max(body) > 0x7F:
        raise CodecError("high bit")
    covered, crc = body[:-5], body[-5:]
    if _crc_groups(covered) != crc:
        raise CodecError("checksum")
    if covered[0] != _VERSION:
        raise CodecError("version")
    msg_id, index, total, length = (
        covered[i] | (covered[i + 1] << 7) for i in (2, 4, 6, 8))
    packed = covered[10:]
    if length != len(packed):
        raise CodecError("length")
    if not 0 < total <= (MAX_MESSAGE + CHUNK_RAW - 1) // CHUNK_RAW or index >= total:
        raise CodecError("index")
    payload = unpack7(packed)
    if len(payload) > CHUNK_RAW or (index + 1 < total and len(payload) != CHUNK_RAW):
        raise CodecError("piece size")
    return covered[1], msg_id, index, total, payload


class Reassembler:
    """Puts multi-frame messages back together. Keeps at most one unfinished message."""

    def __init__(self):
        self._head = None
        self._next = 0
        self._started = 0.0
        self._data = bytearray()
        self.dropped = 0

    def push(self, frame, now):
        """Returns (type, bytes) when a message is complete, else None."""
        msg_type, msg_id, index, total, payload = frame
        if self._head is not None and now - self._started > REASSEMBLY_TIMEOUT:
            self._drop()
        if index == 0:
            if self._head is not None:
                self._drop()
            if total == 1:
                return msg_type, payload
            self._head = (msg_type, msg_id, total)
            self._next = 1
            self._started = now
            self._data = bytearray(payload)
            return None
        if self._head is None:
            return None
        fits = len(self._data) + len(payload) <= MAX_MESSAGE
        if self._head != (msg_type, msg_id, total) or index != self._next or not fits:
            self._drop()
            return None
        self._data.extend(payload)
        self._next += 1
        if self._next < total:
            return None
        self._head = None
        return msg_type, bytes(self._data)

    def _drop(self):
        self._head = None
        self._data = bytearray()
        self.dropped += 1


# ---------------------------------------------------------------- keys and values

_BOOL = (BOOL, 0, 1)
_UNIT = (FLOAT, 0.0, 1.0)
_BIPOLAR = (FLOAT, -1.0, 1.0)
_TEXT = (TEXT, 0, 0)
_COLOR = (COLOR, 0, 0xFFFFFF)

# Position in each tuple = parameter number on the wire.
_TRANSPORT_DOMAINS = (_BOOL, _BOOL, _BOOL, (FLOAT, MIN_BPM, MAX_BPM), _BOOL,
                      (INT, 0, 0x7FFFFFFF))
_MIXER_DOMAINS = (_UNIT, _BIPOLAR, _BOOL, _BOOL, _BOOL, _BIPOLAR, _TEXT, _COLOR,
                  _UNIT, _UNIT, _UNIT)
_CHANNEL_DOMAINS = (_UNIT, _BIPOLAR, _BIPOLAR, _BOOL, _BOOL, _TEXT, _COLOR,
                    (INT, 0, MAX_MIXER_TRACK))
_PATTERN_DOMAINS = (_TEXT, _COLOR)
_PLAYLIST_DOMAINS = (_BOOL, _BOOL, _TEXT, _COLOR)


def domain(key):
    """Returns (kind, lowest, highest) for a key, or raises CodecError."""
    tag, a, b, c = key
    if tag == TRANSPORT and a < 6:
        return _TRANSPORT_DOMAINS[a]
    if tag == MIXER and a <= MAX_MIXER_TRACK and b < 11 and (b < 8 or c <= MAX_EQ_BAND):
        return _MIXER_DOMAINS[b]
    if tag == CHANNEL and a <= MAX_CHANNEL and b < 8:
        return _CHANNEL_DOMAINS[b]
    if tag == STEP and 1 <= a <= MAX_PATTERN and b <= MAX_CHANNEL and c <= MAX_STEP:
        return _BOOL
    if tag == PATTERN and 1 <= a <= MAX_PATTERN and b < 2:
        return _PATTERN_DOMAINS[b]
    if tag == PLAYLIST and 1 <= a <= MAX_PLAYLIST_TRACK and b < 4:
        return _PLAYLIST_DOMAINS[b]
    if tag == CHANNEL_PLUGIN and a <= MAX_CHANNEL and b <= MAX_PLUGIN_PARAM:
        return _UNIT
    if (tag == MIXER_PLUGIN and a <= MAX_MIXER_TRACK and b <= MAX_PLUGIN_PARAM
            and c <= MAX_MIXER_SLOT):
        return _UNIT
    if tag == SELECTED_PATTERN:
        return (INT, 1, MAX_PATTERN)
    if tag == SELECTED_CHANNEL:
        return (INT, 0, MAX_CHANNEL)
    if tag == SELECTED_TRACK:
        return (INT, 0, MAX_MIXER_TRACK)
    raise CodecError("unknown key")


def _is_hidden(char):
    code = ord(char)
    return (code < 0x20 or 0x7F <= code < 0xA0 or code == 0x061C
            or 0x200B <= code <= 0x200F or 0x2028 <= code <= 0x202E
            or 0x2060 <= code <= 0x206F or code == 0xFEFF
            or 0xD800 <= code <= 0xDFFF
            or 0xFFF9 <= code <= 0xFFFB or 0xE0000 <= code <= 0xE007F)


def clean_text(text, limit):
    """Removes control and text-direction characters and cuts to `limit` characters."""
    text = str(text)[:limit * 8 + 64]
    return "".join(ch for ch in text if not _is_hidden(ch)).strip()[:limit].strip()


def sanitize(key, kind, value):
    """Returns a value that is safe to hand to FL Studio, or raises CodecError."""
    want, low, high = domain(key)
    if kind != want:
        raise CodecError("wrong kind")
    if kind == BOOL:
        return bool(value)
    if kind == FLOAT:
        value = float(value)
        # NaN is the only number that differs from itself.
        if value != value or value in (float("inf"), float("-inf")):
            raise CodecError("not a number")
        return min(high, max(low, value)) + 0.0
    if kind == INT:
        return min(high, max(low, int(value)))
    if kind == TEXT:
        return clean_text(value, MAX_LABEL)
    return int(value) & 0xFFFFFF


# ---------------------------------------------------------------- message bodies

def _text_bytes(text):
    raw = clean_text(text, MAX_TEXT).encode("utf-8", "replace")
    return struct.pack("<H", len(raw)) + raw


def encode_change(key, guard, kind, value):
    head = struct.pack("<BHHHIB", key[0], key[1], key[2], key[3], guard & 0xFFFFFFFF, kind)
    if kind == BOOL:
        return head + (b"\x01" if value else b"\x00")
    if kind == FLOAT:
        return head + struct.pack("<f", value)
    if kind == INT:
        return head + struct.pack("<i", value)
    if kind == TEXT:
        return head + _text_bytes(value)
    return head + struct.pack("<I", value & 0xFFFFFF)


def encode_body(msg_type, fields):
    """Encodes the named fields of a message (same names as in the golden vectors)."""
    if msg_type in (SET, CHANGED):
        changes = fields["changes"]
        if len(changes) > MAX_CHANGES:
            raise CodecError("too many changes")
        return struct.pack("<H", len(changes)) + b"".join(encode_change(*c) for c in changes)
    if msg_type in (REQUEST_STATE, STATE_BEGIN, STATE_END, PROJECT_LOADED):
        return b""
    if msg_type in (PING, PONG):
        return struct.pack("<I", fields["nonce"])
    if msg_type == REJECTED:
        return struct.pack("<BHHHB", *(tuple(fields["key"]) + (fields["reason"],)))
    if msg_type in (HINT, LOG):
        return _text_bytes(fields["text"])
    if msg_type == CAPABILITIES:
        return (struct.pack("<IHI", fields["session"], fields["api_version"], fields["features"])
                + _text_bytes(fields["script_version"]) + _text_bytes(fields["fl_version"]))
    if msg_type == HELLO:
        return struct.pack("<I", fields["session"]) + _text_bytes(fields["app_version"])
    if msg_type == CONFIGURE:
        return struct.pack("<B", fields["groups"])
    if msg_type == JAM:
        return bytes(fields["event"])
    raise CodecError("unknown type")


class _Reader:
    def __init__(self, data):
        self._data = data
        self._pos = 0

    def take(self, count):
        end = self._pos + count
        if end > len(self._data):
            raise CodecError("truncated")
        piece = self._data[self._pos:end]
        self._pos = end
        return piece

    def unpack(self, fmt):
        return struct.unpack(fmt, self.take(struct.calcsize(fmt)))

    def text(self):
        (length,) = self.unpack("<H")
        try:
            return self.take(length).decode("utf-8")
        except UnicodeDecodeError:
            raise CodecError("bad text")

    def at_end(self):
        return self._pos == len(self._data)


def _read_change(reader):
    tag, a, b, c, guard, kind = reader.unpack("<BHHHIB")
    if kind == BOOL:
        (value,) = reader.unpack("<B")
        if value > 1:
            raise CodecError("bad bool")
        value = value == 1
    elif kind == FLOAT:
        (value,) = reader.unpack("<f")
    elif kind == INT:
        (value,) = reader.unpack("<i")
    elif kind == TEXT:
        value = reader.text()
    elif kind == COLOR:
        (value,) = reader.unpack("<I")
    else:
        raise CodecError("unknown kind")
    key = (tag, a, b, c)
    return key, guard, kind, sanitize(key, kind, value)


def _check_jam(event):
    kind, x, y = event
    limits = {NOTE_ON: (128, 128), NOTE_OFF: (128, 256), CONTROL_CHANGE: (120, 128),
              PITCH_BEND: (128, 128), ALL_NOTES_OFF: (256, 256)}
    if kind not in limits or x >= limits[kind][0] or y >= limits[kind][1]:
        raise CodecError("bad jam event")


def decode_body(msg_type, body):
    """Reverses encode_body. Raises CodecError for anything unexpected."""
    reader = _Reader(body)
    if msg_type in (SET, CHANGED):
        (count,) = reader.unpack("<H")
        if count > MAX_CHANGES:
            raise CodecError("too many changes")
        fields = {"changes": [_read_change(reader) for _ in range(count)]}
    elif msg_type in (REQUEST_STATE, STATE_BEGIN, STATE_END, PROJECT_LOADED):
        fields = {}
    elif msg_type in (PING, PONG):
        fields = {"nonce": reader.unpack("<I")[0]}
    elif msg_type == JAM:
        fields = {"event": list(reader.unpack("<BBB"))}
        _check_jam(fields["event"])
    elif msg_type == CONFIGURE:
        fields = {"groups": reader.unpack("<B")[0]}
    elif msg_type in (HINT, LOG):
        fields = {"text": clean_text(reader.text(), MAX_TEXT)}
    elif msg_type == HELLO:
        session = reader.unpack("<I")[0]
        fields = {"session": session, "app_version": clean_text(reader.text(), MAX_TEXT)}
    elif msg_type == CAPABILITIES:
        session, api_version, features = reader.unpack("<IHI")
        fields = {"session": session, "api_version": api_version, "features": features,
                  "script_version": reader.text(), "fl_version": reader.text()}
    elif msg_type == REJECTED:
        tag, a, b, c, reason = reader.unpack("<BHHHB")
        domain((tag, a, b, c))
        if reason > FAILED:
            raise CodecError("bad reason")
        fields = {"key": [tag, a, b, c], "reason": reason}
    else:
        raise CodecError("unknown type")
    if not reader.at_end():
        raise CodecError("trailing bytes")
    return fields
