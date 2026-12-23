# 3. Two virtual MIDI ports with SysEx

**Decision.** Talk to FL Studio only through its official MIDI scripting, over two one-way
loopMIDI ports.
**Why.** FL Studio's built-in Python is not a safe place for sockets, threads or slow file
access: they can freeze the program. MIDI is the one channel FL Studio officially supports.
Two ports, because on one port each side would hear its own messages.
**Cost.** The user installs loopMIDI once. SysEx carries only 7 bits per byte, so data is packed.
