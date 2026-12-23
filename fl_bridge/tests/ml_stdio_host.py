"""Runs the real FL Studio script against the pretend FL Studio, driven over stdin.

Used by crates/mixerlink-fl-bridge/tests/python_end_to_end.rs. One command per line:
  sysex <hex>             a SysEx message arrives
  idle                    FL Studio calls OnIdle
  volume <track> <value>  the user moves a mixer fader
  show <track>            asks for a fader position, answered with "= <value>"
Every command is answered with "frame <hex>" lines for what the script sent, then ".".
"""

import os
import sys

sys.dont_write_bytecode = True
HERE = os.path.dirname(os.path.abspath(__file__))
sys.path[:0] = [HERE, os.path.join(HERE, "..", "MixerLink")]

import ml_mock_fl

studio = ml_mock_fl.FakeStudio()
studio.install()

import device_MixerLink as script


class Event:
    status = 0xF0
    handled = False

    def __init__(self, sysex):
        self.sysex = sysex


def main():
    script.OnInit()
    for line in sys.stdin:
        command, *rest = line.split()
        if command == "sysex":
            script.OnSysEx(Event(bytes.fromhex(rest[0])))
        elif command == "idle":
            script.OnIdle()
        elif command == "volume":
            studio.tracks[int(rest[0])].volume = float(rest[1])
        elif command == "show":
            print("=", studio.tracks[int(rest[0])].volume)
        for frame in studio.sent:
            print("frame", frame.hex())
        studio.sent.clear()
        print(".", flush=True)
    script.OnDeInit()


main()
