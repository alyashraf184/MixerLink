# 6. Long-term device key, short-lived certificates

**Decision.** TLS certificates are new for every room. A separate Ed25519 device key, kept on
disk, signs the handshake transcript.
**Why.** The brief asked for throw-away certificates *and* for "remember this device". Something
has to stay the same to be remembered; the device key is that something, and it never
encrypts traffic.
**Cost.** The key file must stay private. It lives in `%LOCALAPPDATA%\MixerLink`, which other
normal users of the PC cannot read. Programs running as the same user can.
