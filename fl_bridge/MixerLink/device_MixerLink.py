# name=MixerLink
# supportedDevices=MixerLink-ToFL
"""MixerLink bridge for FL Studio.

FL Studio calls the On... functions below. All they do is pass the call on to
ml_state.Session and make sure that no error ever reaches FL Studio.

This script opens no files, no network connections and no threads. It only talks over
the two virtual MIDI cables MixerLink-ToFL (in) and MixerLink-FromFL (out).
"""

import ml_capabilities
import ml_codec
import ml_state

ML_FILE_VERSION = "0.1.0"

_session = None


def _safely(function):
    """An error inside a callback is reported to MixerLink instead of FL Studio."""
    def wrapper(*args):
        try:
            if _session is not None or function.__name__ == "OnInit":
                function(*args)
        except Exception as error:
            _report(function.__name__, error)
    wrapper.__name__ = function.__name__
    return wrapper


def _report(where, error):
    try:
        if _session is not None:
            _session.log("{}: {}".format(where, type(error).__name__))
    except Exception:
        pass


@_safely
def OnInit():
    global _session
    versions = {ML_FILE_VERSION, ml_codec.ML_FILE_VERSION,
                ml_capabilities.ML_FILE_VERSION, ml_state.ML_FILE_VERSION}
    if _session is not None:
        _session.unlink()
    _session = ml_state.Session()
    if len(versions) > 1:
        # FL Studio keeps old modules in memory after an update.
        _session.fl.hint("MixerLink was updated: please restart FL Studio")
    elif not _session.fl.output_connected():
        _session.fl.hint("MixerLink: set the output port MixerLink-FromFL in MIDI settings")
    else:
        _session.fl.hint("MixerLink script is ready")


@_safely
def OnDeInit():
    global _session
    try:
        _session.unlink()
    finally:
        _session = None


@_safely
def OnSysEx(event):
    data = bytes(event.sysex or b"")
    event.handled = True
    # Some versions may leave out the first and last byte of a SysEx message.
    if data[:1] == b"\x7d":
        data = b"\xf0" + data
        if data[-1] != 0xF7:
            data += b"\xf7"
    _session.receive(data)


@_safely
def OnMidiMsg(event):
    # Only MixerLink messages may do anything on this port: no notes, no controllers.
    if event.status < 0xF0:
        event.handled = True


@_safely
def OnIdle():
    _session.idle()


@_safely
def OnRefresh(flags):
    _session.refresh(int(flags))


@_safely
def OnDirtyMixerTrack(index):
    _session.dirty_mixer_track(int(index))


@_safely
def OnDirtyChannel(index, *_flags):
    _session.dirty_channel(int(index))


@_safely
def OnProjectLoad(status):
    _session.project_load(int(status))
